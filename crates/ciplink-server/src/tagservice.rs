//! The tag service: what every northbound protocol needs from the PLC workers, whatever it speaks. A client
//! subscribes sets of tag names and gets their values and qualities as they change, writes (plain or momentary)
//! with a result, browses the controller's tags and reads their info; every write is audited, and pages learn
//! their tags. A protocol implements [`Sink`] for each of its clients and calls the service on its task.
//!
//! One task owns the service and handles one [`Msg`] at a time (protocol calls, worker events, timers), so
//! nothing here needs a lock. The WebSocket protocol (`crate::ws`) is the first protocol on it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use indexmap::IndexMap;
use serde_json::{Map, Value as Json, json};
use tokio::sync::{mpsc, oneshot};

use crate::audit::{Audit, iso_now};
use crate::config::{Config, TokenConfig};
use crate::kinds::{PlcState, WriteErrorKind};
use crate::pages::Pages;
use crate::rules::{Rules, glob_match, truthy};
use crate::tagpath::{QName, canonical, split_bit, unquote};
use crate::values::{Entry, from_json, special_floats};
use crate::worker::{Event, PlcWorker, Structure, WriteResult};

/// Page learning is saved at most this often.
#[cfg(not(test))]
const SAVE_DELAY: Duration = Duration::from_secs(2);
/// Before a release refused while connected is written again.
#[cfg(not(test))]
const RETRY_DELAY: Duration = Duration::from_millis(500);
// shorter in tests, as the Python tests set them
#[cfg(test)]
const SAVE_DELAY: Duration = Duration::from_millis(10);
#[cfg(test)]
const RETRY_DELAY: Duration = Duration::from_millis(100);

const BAD_REQUEST: ciplink::ErrorKind = ciplink::ErrorKind::BadRequest;

/// A client's id, unique across protocols.
pub type ClientId = u64;

// ------------------------------------------------------------------------------------------------ the boundary

/// What a northbound protocol gets for one client. Called on the service's task: queue, never block.
pub trait Sink: Send + Sync {
    /// The latest values of subscribed names (as the client named them); several names may share an update.
    fn values(&self, updates: Vec<(String, Arc<Update>)>);
    /// The info of names new to the client, or changed (types known on connect, a reload, descriptions read).
    fn info(&self, info: Vec<(String, TagInfo)>);
    /// A PLC's connection state changed: every PLC's state, in config order.
    fn status(&self, states: &[(String, PlcState)]);
    /// A PLC's tag table was reloaded (online edit, download).
    fn meta(&self, plc: &str);
    /// A write the client made with a `reply_to` finished.
    fn write_done(&self, reply_to: Json, result: &WriteResult);
}

/// A changed value. It is serialized at most once (`[value, quality, t, error]`), however many clients get it.
#[derive(Debug)]
pub struct Update {
    /// The cache entry.
    pub entry: Entry,
    json: OnceLock<Arc<str>>,
}

impl Update {
    /// An update of this entry.
    pub fn new(entry: Entry) -> Arc<Self> {
        Arc::new(Update {
            entry,
            json: OnceLock::new(),
        })
    }

    /// The entry as JSON text.
    pub fn json(&self) -> Arc<str> {
        Arc::clone(
            self.json
                .get_or_init(|| self.entry.to_json().to_string().into()),
        )
    }
}

/// What a client is told about a tag: its type, whether its token may write it, its poll rate and settings.
#[derive(Clone, Debug, PartialEq)]
pub struct TagInfo {
    /// The type name, None while unknown (not connected, no such tag); `BOOL` for a bit.
    pub type_name: Option<String>,
    /// Dims of a whole array.
    pub dims: Option<Vec<u64>>,
    /// The tag settings make it writable and the client's token may write it.
    pub writable: bool,
    /// How often it is read at tier 1.
    pub rate_ms: u64,
    /// The poll group (or decorator) that sets the rate.
    pub group: Option<String>,
    /// `min`, `max`, `units`, `deadband` and `bits` as the settings give them (none for a bit).
    pub settings: Map<String, Json>,
    /// The settings' description, else the controller's (none for a bit).
    pub description: Option<Json>,
}

impl TagInfo {
    /// The info record of the protocol: `type`, `dims`, `writable`, `rate_ms`, `group`, the settings and
    /// `description`.
    pub fn to_json(&self) -> Json {
        let mut record = Map::new();
        record.insert("type".into(), json!(self.type_name));
        if let Some(dims) = &self.dims {
            record.insert("dims".into(), json!(dims));
        }
        record.insert("writable".into(), json!(self.writable));
        record.insert("rate_ms".into(), json!(self.rate_ms));
        record.insert("group".into(), json!(self.group));
        record.extend(self.settings.clone());
        if let Some(d) = &self.description {
            record.insert("description".into(), d.clone());
        }
        Json::Object(record)
    }
}

/// A write of a momentary button: a press, or one of the releases.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Momentary {
    /// Writes true and arms the watchdog.
    Press,
    /// Writes false.
    Release,
    /// The watchdog's release.
    Timeout,
    /// The release of a client that went away.
    Disconnect,
}

impl Momentary {
    /// `press`, `release`, `timeout` or `disconnect`, as the audit log says.
    pub fn as_str(self) -> &'static str {
        match self {
            Momentary::Press => "press",
            Momentary::Release => "release",
            Momentary::Timeout => "timeout",
            Momentary::Disconnect => "disconnect",
        }
    }

    /// A release (it always goes out, and is written again if it fails for a reason a retry may fix).
    pub fn is_release(self) -> bool {
        self != Momentary::Press
    }
}

/// A name as a client gave it, resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Qualified {
    /// The PLC and tag it reads and writes (a bit alias as its bit).
    pub qname: QName,
    /// The tag as the client spelled it, indexes made canonical.
    pub sent: String,
}

/// Messages to the service's task.
pub enum Msg {
    /// A client connected with a valid token.
    Open(ClientId, TokenConfig, Arc<dyn Sink>),
    /// Runs on the service (a protocol's request).
    Call(Box<dyn FnOnce(&mut TagService) + Send>),
    /// A client went away.
    Close(ClientId),
    /// A worker's event.
    Worker(Event),
    /// A write finished.
    WriteDone(Box<WriteDone>),
    /// A pressed button's watchdog fired.
    Timeout(ClientId, QName, u64),
    /// Write an owed release again.
    Resend(QName),
    /// Save the learned pages.
    SavePages,
    /// Release everything, stop the workers, save, flush the audit log.
    Stop(oneshot::Sender<()>),
}

/// Runs `f` on the service's task and returns its result; None once the service has stopped.
pub async fn ask<R: Send + 'static>(
    tx: &mpsc::UnboundedSender<Msg>,
    f: impl FnOnce(&mut TagService) -> R + Send + 'static,
) -> Option<R> {
    let (reply, result) = oneshot::channel();
    let call = move |service: &mut TagService| {
        let _ = reply.send(f(service));
    };
    tx.send(Msg::Call(Box::new(call))).ok()?;
    result.await.ok()
}

/// A finished write and where its result goes.
pub struct WriteDone {
    client: ClientId,
    token: TokenConfig,
    reply_to: Option<Json>,
    /// None when the name did not resolve
    qname: Option<QName>,
    /// the name as the client gave it
    name: String,
    momentary: Option<Momentary>,
    /// queued to a worker (counted in the client's writes), not refused by the service
    queued: bool,
    result: WriteResult,
}

/// What HTTP handlers read without asking the service's task.
pub struct Shared {
    /// The config.
    pub config: Arc<Config>,
    /// The tag settings.
    pub rules: Arc<Rules>,
    /// The PLC workers in config order.
    pub workers: IndexMap<String, Arc<PlcWorker>>,
    /// Open clients.
    pub sessions: AtomicUsize,
    /// Writes queued to a worker, momentary included.
    pub writes: AtomicU64,
    /// Writes rejected by the service's checks.
    pub write_rejects: AtomicU64,
    /// Buttons released by their watchdog.
    pub momentary_timeouts: AtomicU64,
    /// Audit log lines that could not be written (and are lost).
    pub audit_errors: Arc<AtomicU64>,
    /// When the server was built (its uptime).
    pub started: std::time::Instant,
    /// The MQTT publisher's broker link (all zero without `[mqtt]`).
    pub mqtt: crate::mqtt::MqttStats,
}

impl Shared {
    /// The tag settings make the tag writable and a write pattern of the token matches one of `names` (the tag
    /// as qualified names: as resolved, as the client spelled it).
    pub(crate) fn writable_by(
        &self,
        token: &TokenConfig,
        plc: &str,
        tag: &str,
        names: &[&str],
    ) -> bool {
        truthy(self.rules.effective(plc, tag).get("writable")) && TagService::allowed(token, names)
    }

    /// PLC name -> connection state, in config order.
    pub fn states(&self) -> Vec<(String, PlcState)> {
        self.workers
            .iter()
            .map(|(name, w)| (name.clone(), w.state()))
            .collect()
    }

    /// The token with this secret (compared in constant time).
    pub fn authenticate(&self, secret: Option<&str>) -> Option<TokenConfig> {
        let secret = secret?;
        self.config
            .tokens
            .values()
            .find(|t| constant_time_eq(t.secret.as_bytes(), secret.as_bytes()))
            .cloned()
    }
}

pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for (i, x) in a.iter().enumerate() {
        diff |= usize::from(x ^ b.get(i).copied().unwrap_or(!x));
    }
    diff == 0
}

// ------------------------------------------------------------------------------------------------ the service

struct Sub {
    tier: u8,
    /// name as the client gave it -> the tag it reads
    tags: IndexMap<String, QName>,
    /// the page it follows: it gets the tags the page learns
    follow: Option<String>,
}

struct Client {
    token: TokenConfig,
    sink: Arc<dyn Sink>,
    /// subscriptions by the protocol's key
    subs: IndexMap<String, Sub>,
    info_sent: HashSet<String>,
    /// qname -> (watchdog generation, name as given), in press order (released in that order on disconnect)
    pressed: IndexMap<QName, (u64, String)>,
    /// writes queued to a worker and not done yet
    writes: usize,
}

/// min/max check of a number, or of every number in a list or object; bools and non-numbers pass.
fn in_range(value: &Json, lo: Option<f64>, hi: Option<f64>) -> bool {
    match value {
        Json::Object(map) => map.values().all(|v| in_range(v, lo, hi)),
        Json::Array(items) => items.iter().all(|v| in_range(v, lo, hi)),
        Json::Number(n) => {
            let v = n.as_f64().unwrap_or(0.0);
            lo.is_none_or(|lo| v >= lo) && hi.is_none_or(|hi| v <= hi)
        }
        // the infinities a REAL write takes as text; NaN is in no range
        Json::String(s) => match s.as_str() {
            "Infinity" => hi.is_none(),
            "-Infinity" => lo.is_none(),
            "NaN" => lo.is_none() && hi.is_none(),
            _ => true,
        },
        _ => true,
    }
}

/// The service's state; see the module docs.
pub struct TagService {
    shared: Arc<Shared>,
    tx: mpsc::UnboundedSender<Msg>,
    clients: HashMap<ClientId, Client>,
    /// qname -> tier -> subscriptions across clients
    refs: HashMap<QName, BTreeMap<u8, usize>>,
    /// qname -> client -> its names of it
    subscribers: HashMap<QName, HashMap<ClientId, HashSet<String>>>,
    pages: Pages,
    /// qname -> (token, client, name, momentary) of a release the PLC never got, sent on connect
    owed: HashMap<QName, (TokenConfig, ClientId, String, Momentary)>,
    /// plc -> its always tags, each holding one tier-1 reference
    always: HashMap<String, HashSet<String>>,
    audit: Audit,
    generation: u64,
}

impl TagService {
    /// The service of these workers; `tx` sends to its own task (timers, write results).
    pub fn new(shared: Arc<Shared>, tx: mpsc::UnboundedSender<Msg>) -> Self {
        let config = Arc::clone(&shared.config);
        let pages = Pages::load(config.pages_file.as_deref(), |plc| {
            config.plcs.contains_key(plc)
        });
        let audit = Audit::start(config.audit_log.clone(), Arc::clone(&shared.audit_errors));
        let mut service = TagService {
            shared,
            tx,
            clients: HashMap::new(),
            refs: HashMap::new(),
            subscribers: HashMap::new(),
            pages,
            owed: HashMap::new(),
            always: HashMap::new(),
            audit,
            generation: 0,
        };
        let plcs: Vec<String> = service.shared.workers.keys().cloned().collect();
        for plc in plcs {
            service.update_always(&plc);
        }
        service
    }

    /// Runs the service until a Stop message; starts the workers first.
    pub async fn run(mut self, mut rx: mpsc::UnboundedReceiver<Msg>) {
        for worker in self.shared.workers.values() {
            worker.start();
        }
        while let Some(msg) = rx.recv().await {
            if let Some(done) = self.dispatch(msg) {
                self.stop();
                let _ = done.send(());
                return;
            }
        }
        self.stop();
    }

    /// Handles one message; a Stop is returned for the caller to stop.
    fn dispatch(&mut self, msg: Msg) -> Option<oneshot::Sender<()>> {
        match msg {
            Msg::Open(id, token, sink) => self.open(id, token, sink),
            Msg::Call(f) => f(self),
            Msg::Close(id) => self.close(id),
            Msg::Worker(event) => self.worker_event(event),
            Msg::WriteDone(done) => self.write_done(*done),
            Msg::Timeout(id, qname, generation) => self.timeout(id, &qname, generation),
            Msg::Resend(qname) => self.resend(&qname),
            Msg::SavePages => self.pages.save(),
            Msg::Stop(done) => return Some(done),
        }
        None
    }

    fn stop(&mut self) {
        let ids: Vec<ClientId> = self.clients.keys().copied().collect();
        for id in ids {
            self.close(id); // queues the releases of pressed tags, which the workers still run
        }
        let workers: Vec<Arc<PlcWorker>> = self.shared.workers.values().cloned().collect();
        tokio::task::block_in_place(|| {
            for worker in &workers {
                worker.stop();
            }
        });
        if self.pages.save_scheduled {
            self.pages.save();
        }
        self.audit.close();
    }

    /// The config, rules, workers and counters.
    pub fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    fn worker(&self, plc: &str) -> Option<&Arc<PlcWorker>> {
        self.shared.workers.get(plc)
    }

    fn later(&self, delay: Duration, msg: Msg) {
        let tx = self.tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let _ = tx.send(msg);
        });
    }

    // -------------------------------------------------------------------------------------------- clients

    /// A client connected with this token; `sink` gets what it is told.
    pub fn open(&mut self, id: ClientId, token: TokenConfig, sink: Arc<dyn Sink>) {
        self.clients.insert(
            id,
            Client {
                token,
                sink,
                subs: IndexMap::new(),
                info_sent: HashSet::new(),
                pressed: IndexMap::new(),
                writes: 0,
            },
        );
        self.shared
            .sessions
            .store(self.clients.len(), Ordering::Relaxed);
    }

    /// A client went away: its subscriptions go and its pressed buttons are released.
    pub fn close(&mut self, id: ClientId) {
        let keys: Vec<String> = self
            .clients
            .get(&id)
            .map(|c| c.subs.keys().cloned().collect())
            .unwrap_or_default();
        for key in keys {
            self.unsubscribe(id, &key);
        }
        let Some(client) = self.clients.remove(&id) else {
            return;
        };
        self.shared
            .sessions
            .store(self.clients.len(), Ordering::Relaxed);
        for (_, (_, name)) in client.pressed {
            self.submit(
                &client.token,
                id,
                None,
                &name,
                &json!(false),
                Some(Momentary::Disconnect),
                None,
            );
        }
    }

    /// The token a client connected with.
    pub fn token(&self, id: ClientId) -> Option<&TokenConfig> {
        self.clients.get(&id).map(|c| &c.token)
    }

    // -------------------------------------------------------------------------------------------- catalog

    /// Every PLC's connection state, in config order.
    pub fn states(&self) -> Vec<(String, PlcState)> {
        self.shared.states()
    }

    /// The controller structure (tags and types) a PLC last loaded, to browse; None for an unknown PLC.
    pub fn catalog(&self, plc: &str) -> Option<Arc<Structure>> {
        self.worker(plc).map(|w| w.structure())
    }

    /// The latest value of a tag, if it is read.
    pub fn value(&self, qname: &QName) -> Option<Entry> {
        self.worker(&qname.plc)?.snapshot(&qname.tag)
    }

    /// Resolves a name: `<plc>/<tag>`, or a tag of the only PLC; indexes canonical, a bit alias as its bit.
    pub fn qualify(&self, name: &str) -> Result<Qualified, String> {
        let (plc, tag) = self.shared.config.qualify(name)?;
        let s7plus = self
            .shared
            .config
            .plcs
            .get(plc)
            .is_some_and(|p| p.protocol == "s7plus");
        // a TIA-quoted name is its unquoted name: same tag, same settings
        let sent = canonical(&if s7plus { unquote(tag) } else { tag.to_owned() });
        let resolved = self.shared.rules.resolve(plc, &sent);
        Ok(Qualified {
            qname: QName::new(plc, resolved),
            sent,
        })
    }

    fn allowed(token: &TokenConfig, qnames: &[&str]) -> bool {
        token
            .write
            .iter()
            .any(|p| qnames.iter().any(|q| glob_match(p, q)))
    }

    /// The info of a resolved tag for a token; `sent` is the tag as the client spelled it (write patterns may
    /// match either).
    pub fn describe(&self, token: &TokenConfig, qname: &QName, sent: &str) -> TagInfo {
        let (plc, tag) = (qname.plc.as_str(), qname.tag.as_str());
        let rule = self.shared.rules.effective(plc, tag);
        let group = self.shared.rules.group(plc, tag);
        let bit = split_bit(tag).is_some();
        // S7comm-plus has no bit access to a word: its driver refuses a bit write
        let s7plus = self
            .shared
            .config
            .plcs
            .get(plc)
            .is_some_and(|p| p.protocol == "s7plus");
        let writable = !(bit && s7plus)
            && self.shared.writable_by(
                token,
                plc,
                tag,
                &[&QName::new(plc, sent).to_string(), &qname.to_string()],
            );
        let type_info = if bit {
            crate::worker::TypeInfo {
                type_: Some("BOOL".into()),
                dims: None,
            }
        } else {
            self.worker(plc)
                .map(|w| w.type_info(tag))
                .unwrap_or_default()
        };
        let mut info = TagInfo {
            type_name: type_info.type_,
            dims: type_info.dims,
            writable,
            rate_ms: group
                .as_ref()
                .map_or(self.shared.config.cycle_ms, |g| g.rate_ms),
            group: group.map(|g| g.name),
            settings: Map::new(),
            description: None,
        };
        if bit {
            return info;
        }
        for key in ["min", "max", "units", "deadband", "bits"] {
            if let Some(v) = rule.get(key).filter(|v| !v.is_null()) {
                info.settings.insert(key.into(), v.clone());
            }
        }
        info.description = rule
            .get("description")
            .filter(|d| truthy(Some(d)))
            .cloned()
            .or_else(|| {
                self.worker(plc)
                    .and_then(|w| w.description(tag))
                    .map(Json::String)
            });
        info
    }

    /// The info of a client's name of `qname`.
    fn info_of(&self, token: &TokenConfig, qname: &QName, name: &str) -> TagInfo {
        let sent = self.qualify(name).map(|q| q.sent).unwrap_or_default();
        self.describe(token, qname, &sent)
    }

    // -------------------------------------------------------------------------------------------- worker events

    fn worker_event(&mut self, event: Event) {
        match event {
            Event::Values(plc, changes) => {
                // one call per client: the changes of a read go out together
                let mut per_client: HashMap<ClientId, Vec<(String, Arc<Update>)>> = HashMap::new();
                for (tag, entry) in changes {
                    let qname = QName::new(plc.clone(), tag);
                    let Some(subs) = self.subscribers.get(&qname) else {
                        continue;
                    };
                    let update = Update::new(entry);
                    for (id, names) in subs {
                        let pending = per_client.entry(*id).or_default();
                        pending
                            .extend(names.iter().map(|name| (name.clone(), Arc::clone(&update))));
                    }
                }
                for (id, updates) in per_client {
                    if let Some(client) = self.clients.get(&id) {
                        client.sink.values(updates);
                    }
                }
            }
            Event::Status(plc, state) => {
                let states = self.shared.states();
                for client in self.clients.values() {
                    client.sink.status(&states);
                }
                if state == PlcState::Connected {
                    // types are known now
                    self.update_always(&plc);
                    self.requalify(&plc);
                    self.send_info(&plc, None);
                    let owed: Vec<QName> =
                        self.owed.keys().filter(|q| q.plc == plc).cloned().collect();
                    for qname in owed {
                        self.resend(&qname);
                    }
                }
            }
            Event::Meta(plc) => {
                for client in self.clients.values() {
                    client.sink.meta(&plc);
                }
                self.update_always(&plc);
                self.requalify(&plc);
                self.send_info(&plc, None);
            }
            Event::Info(plc, tags) => {
                let tags: HashSet<String> = tags.into_iter().collect();
                self.send_info(&plc, Some(&tags));
            }
        }
    }

    /// Holds a tier-1 reference on each always tag; called again once the types are known or reloaded.
    fn update_always(&mut self, plc: &str) {
        let new: HashSet<String> = self.shared.rules.always(plc).into_iter().collect();
        let old = self.always.remove(plc).unwrap_or_default();
        let mut added: Vec<&String> = new.difference(&old).collect();
        added.sort();
        for tag in added {
            self.add_ref(&QName::new(plc, tag.as_str()), 1);
        }
        let gone: Vec<QName> = old
            .difference(&new)
            .map(|t| QName::new(plc, t.as_str()))
            .collect();
        if !gone.is_empty() {
            self.drop_refs(1, &gone);
        }
        self.always.insert(plc.to_owned(), new);
    }

    /// Resolves the subscribed names of the PLC again once its types are known or reloaded: a bit alias from a
    /// `[udt]` entry only resolves then. A sub whose names now resolve elsewhere moves its references.
    fn requalify(&mut self, plc: &str) {
        let ids: Vec<ClientId> = self.clients.keys().copied().collect();
        for id in ids {
            let keys: Vec<String> = self.clients[&id].subs.keys().cloned().collect();
            for key in keys {
                let (tier, old_tags) = {
                    let sub = &self.clients[&id].subs[&key];
                    (sub.tier, sub.tags.clone())
                };
                let mut tags = old_tags.clone();
                for (name, qname) in &old_tags {
                    if qname.plc == plc
                        && let Ok(q) = self.qualify(name)
                    {
                        tags.insert(name.clone(), q.qname);
                    }
                }
                if tags == old_tags {
                    continue;
                }
                let old: HashSet<QName> = old_tags.values().cloned().collect();
                let new: HashSet<QName> = tags.values().cloned().collect();
                for qname in new.difference(&old) {
                    self.add_ref(qname, tier);
                }
                let gone: Vec<QName> = old.difference(&new).cloned().collect();
                self.drop_refs(tier, &gone);
                if let Some(sub) = self.clients.get_mut(&id).and_then(|c| c.subs.get_mut(&key)) {
                    sub.tags = tags;
                }
                let all: HashSet<QName> = old.union(&new).cloned().collect();
                self.reindex(id, &all);
            }
        }
    }

    /// Sends the info of the PLC's subscribed names again (only of `tags` if given).
    fn send_info(&self, plc: &str, tags: Option<&HashSet<String>>) {
        let mut per_client: HashMap<ClientId, Vec<(String, TagInfo)>> = HashMap::new();
        for (qname, subs) in &self.subscribers {
            if qname.plc != plc || tags.is_some_and(|t| !t.contains(&qname.tag)) {
                continue;
            }
            for (id, names) in subs {
                let Some(client) = self.clients.get(id) else {
                    continue;
                };
                let info = per_client.entry(*id).or_default();
                let mut names: Vec<&String> = names.iter().collect();
                names.sort();
                for name in names {
                    info.push((name.clone(), self.info_of(&client.token, qname, name)));
                }
            }
        }
        for (id, info) in per_client {
            if let Some(client) = self.clients.get(&id) {
                client.sink.info(info);
            }
        }
    }

    // -------------------------------------------------------------------------------------------- subscriptions

    /// Subscribes `names` under the protocol's `key` (replacing a subscription of that key), or with `names` None
    /// the tags `page` learned; the client gets the info of names new to it and the cached values. A tier-1
    /// subscription of names with a page teaches the server that page's tags.
    pub fn subscribe(
        &mut self,
        id: ClientId,
        key: &str,
        names: Option<&[String]>,
        tier: u8,
        page: Option<&str>,
    ) -> Result<(), String> {
        let mut follow = None;
        let mut tags: IndexMap<String, QName> = IndexMap::new();
        match names {
            None => {
                let page = page.ok_or("a subscription needs names or a page")?;
                follow = Some(page.to_owned());
                let max = self.shared.config.max_tags_per_sub;
                for qname in self.pages.of(page).into_iter().take(max) {
                    tags.insert(self.client_name(&qname), self.resolved(&qname));
                }
            }
            Some(names) => {
                // the service's own limit, for every protocol (the WebSocket sink checks it first, before qualifying)
                let max = self.shared.config.max_tags_per_sub;
                if names.len() > max {
                    return Err(format!("at most {max} tags per subscription"));
                }
                for name in names {
                    tags.insert(name.clone(), self.qualify(name)?.qname);
                }
            }
        }
        let Some(client) = self.clients.get_mut(&id) else {
            return Ok(());
        };
        let max = self.shared.config.max_subs_per_session;
        if !client.subs.contains_key(key) && client.subs.len() >= max {
            return Err(format!("at most {max} subscriptions per connection"));
        }
        // replaced: released after the new one counts, so no tag drops out
        let old = client.subs.shift_remove(key);
        client.subs.insert(
            key.to_owned(),
            Sub {
                tier,
                tags: tags.clone(),
                follow: follow.clone(),
            },
        );
        let qnames: HashSet<QName> = tags.values().cloned().collect();
        let mut sorted: Vec<&QName> = qnames.iter().collect();
        sorted.sort_by(|a, b| (&a.plc, &a.tag).cmp(&(&b.plc, &b.tag)));
        for qname in sorted {
            self.add_ref(qname, tier);
        }
        let mut all = qnames.clone();
        if let Some(old) = old {
            let gone: Vec<QName> = old
                .tags
                .values()
                .cloned()
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            self.drop_refs(old.tier, &gone);
            all.extend(gone);
        }
        self.reindex(id, &all);
        let Some(client) = self.clients.get(&id) else {
            return Ok(());
        };
        let mut info = Vec::new();
        let mut snapshot = Vec::new();
        for (name, qname) in &tags {
            if !client.info_sent.contains(name) {
                info.push((name.clone(), self.info_of(&client.token, qname, name)));
            }
            if let Some(entry) = self.value(qname) {
                snapshot.push((name.clone(), Update::new(entry)));
            }
        }
        if let Some(client) = self.clients.get_mut(&id) {
            client
                .info_sent
                .extend(info.iter().map(|(name, _)| name.clone()));
            if !info.is_empty() {
                client.sink.info(info);
            }
            if !snapshot.is_empty() {
                client.sink.values(snapshot);
            }
        }
        if let (Some(page), None, 1) = (page, &follow, tier) {
            self.learn(page, &qnames);
        }
        Ok(())
    }

    /// Drops the subscription of `key`; false if there is none.
    pub fn unsubscribe(&mut self, id: ClientId, key: &str) -> bool {
        let Some(sub) = self
            .clients
            .get_mut(&id)
            .and_then(|c| c.subs.shift_remove(key))
        else {
            return false;
        };
        let qnames: HashSet<QName> = sub.tags.values().cloned().collect();
        let list: Vec<QName> = qnames.iter().cloned().collect();
        self.drop_refs(sub.tier, &list);
        self.reindex(id, &qnames);
        true
    }

    /// One more reference at `tier`; the worker reads the tag at the lowest tier held.
    fn add_ref(&mut self, qname: &QName, tier: u8) {
        let counts = self.refs.entry(qname.clone()).or_default();
        if counts.keys().next().is_none_or(|&min| tier < min)
            && let Some(worker) = self.shared.workers.get(&qname.plc)
        {
            worker.set_tier(&qname.tag, Some(tier));
        }
        *counts.entry(tier).or_default() += 1;
    }

    fn drop_refs(&mut self, tier: u8, qnames: &[QName]) {
        for qname in qnames {
            let Some(counts) = self.refs.get_mut(qname) else {
                continue;
            };
            let before = counts.keys().next().copied();
            if let Some(n) = counts.get_mut(&tier) {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    counts.remove(&tier);
                }
            }
            let after = counts.keys().next().copied();
            if counts.is_empty() {
                self.refs.remove(qname);
            }
            if after != before
                && let Some(worker) = self.shared.workers.get(&qname.plc)
            {
                worker.set_tier(&qname.tag, after);
            }
        }
    }

    /// Rebuilds the client's entries of `subscribers` for these qualified names from its subs.
    fn reindex(&mut self, id: ClientId, qnames: &HashSet<QName>) {
        let Some(client) = self.clients.get_mut(&id) else {
            return;
        };
        let mut names: HashMap<&QName, HashSet<String>> = HashMap::new();
        for sub in client.subs.values() {
            for (name, qname) in &sub.tags {
                if qnames.contains(qname) {
                    names.entry(qname).or_default().insert(name.clone());
                }
            }
        }
        for qname in qnames {
            match names.remove(qname) {
                Some(n) => {
                    self.subscribers
                        .entry(qname.clone())
                        .or_default()
                        .insert(id, n);
                }
                None => {
                    if let Some(subs) = self.subscribers.get_mut(qname) {
                        subs.remove(&id);
                        if subs.is_empty() {
                            self.subscribers.remove(qname);
                        }
                    }
                }
            }
        }
        // a name subscribed again later gets fresh info (its type may be known by then)
        let current: HashSet<&String> = client.subs.values().flat_map(|s| s.tags.keys()).collect();
        client.info_sent.retain(|n| current.contains(n));
    }

    // -------------------------------------------------------------------------------------------- pages

    /// A learned name with its bit alias resolved as the types now say.
    fn resolved(&self, qname: &QName) -> QName {
        QName::new(
            qname.plc.as_str(),
            self.shared.rules.resolve(&qname.plc, &qname.tag),
        )
    }

    /// How a page subscription names a learned tag: unqualified when there is only one PLC.
    fn client_name(&self, qname: &QName) -> String {
        if self.shared.workers.len() == 1 {
            qname.tag.clone()
        } else {
            qname.to_string()
        }
    }

    fn learn(&mut self, page: &str, qnames: &HashSet<QName>) {
        // only tags the PLC has: a client cannot make the server poll and save made-up names
        let mut qnames: Vec<&QName> = qnames.iter().filter(|q| self.exists(q)).collect();
        if qnames.is_empty() {
            return;
        }
        qnames.sort_by(|a, b| (&a.plc, &a.tag).cmp(&(&b.plc, &b.tag)));
        if !self
            .pages
            .learn(page, qnames, self.shared.config.max_tags_per_sub)
        {
            return;
        }
        if self.pages.saved() && !self.pages.save_scheduled {
            self.pages.save_scheduled = true;
            self.later(SAVE_DELAY, Msg::SavePages);
        }
        // page subscriptions follow what their page learns
        let mut follows = Vec::new();
        for (id, client) in &self.clients {
            for (key, sub) in &client.subs {
                if sub.follow.as_deref() == Some(page) {
                    follows.push((*id, key.clone(), sub.tier));
                }
            }
        }
        for (id, key, tier) in follows {
            let _ = self.subscribe(id, &key, None, tier, Some(page));
        }
    }

    /// The tag (a bit: its word) is in the PLC's tag table, as last loaded, and can be read (not a data block).
    fn exists(&self, qname: &QName) -> bool {
        let tag = split_bit(&qname.tag).map_or(qname.tag.as_str(), |(word, _)| word);
        self.worker(&qname.plc).is_some_and(|w| {
            let catalog = &w.structure().catalog;
            catalog.info(tag).is_some() && !catalog.is_container(tag)
        })
    }

    // -------------------------------------------------------------------------------------------- writes

    fn reject(&self, error: &str, kind: impl Into<WriteErrorKind>) -> WriteResult {
        self.shared.write_rejects.fetch_add(1, Ordering::Relaxed);
        WriteResult::failed(error, kind)
    }

    /// A write (or a press or release) from a client; with `reply_to`, the client's sink gets the result.
    pub fn write(
        &mut self,
        id: ClientId,
        reply_to: Option<Json>,
        name: &str,
        value: &Json,
        momentary: Option<Momentary>,
    ) {
        let Some(token) = self.token(id).cloned() else {
            return;
        };
        let (qname, queued) = self.submit(&token, id, reply_to, name, value, momentary, None);
        match (momentary, qname) {
            (Some(Momentary::Press), Some(qname)) if queued => {
                self.owed.remove(&qname);
                self.arm(id, &qname, name);
            }
            (Some(Momentary::Release), Some(qname)) => self.disarm(id, &qname),
            _ => {}
        }
    }

    /// A write the protocol refuses itself (a malformed request): failed with `bad_request`, counted and audited
    /// like the service's own checks. `name` is the name as the protocol shows it.
    pub fn refuse(
        &mut self,
        id: ClientId,
        reply_to: Option<Json>,
        name: &str,
        value: &Json,
        momentary: Option<Momentary>,
        error: &str,
    ) {
        if let Some(token) = self.token(id).cloned() {
            self.submit(&token, id, reply_to, name, value, momentary, Some(error));
        }
    }

    /// The service's checks (or the protocol's `refused` error), then the write is queued (no await in between,
    /// so writes keep their order). Returns (the tag, if the name resolved; whether it was queued); the write's
    /// result comes back as a [`Msg::WriteDone`] either way.
    #[allow(clippy::too_many_arguments)]
    fn submit(
        &mut self,
        token: &TokenConfig,
        id: ClientId,
        reply_to: Option<Json>,
        name: &str,
        value: &Json,
        momentary: Option<Momentary>,
        refused: Option<&str>,
    ) -> (Option<QName>, bool) {
        let (qname, old, mut checked) = match refused {
            Some(error) => (None, Json::Null, Err(self.reject(error, BAD_REQUEST))),
            None => self.check_write(token, name, value, momentary.is_some()),
        };
        // a release the server owes always goes out (the watchdog's, a departed client's, one owed since it failed,
        // the client's own of a button it pressed); other writes wait their turn behind the client's queued ones
        let release = match momentary {
            None | Some(Momentary::Press) => false,
            Some(Momentary::Release) => qname.as_ref().is_some_and(|q| {
                self.owed.contains_key(q)
                    || self
                        .clients
                        .get(&id)
                        .is_some_and(|c| c.pressed.contains_key(q))
            }),
            Some(Momentary::Timeout | Momentary::Disconnect) => true,
        };
        let max = self.shared.config.max_writes_per_session;
        if checked.is_ok() && !release && self.clients.get(&id).is_some_and(|c| c.writes >= max) {
            checked = Err(self.reject("too many writes queued", WriteErrorKind::Busy));
        }
        let queued = checked.is_ok();
        if queued && let Some(c) = self.clients.get_mut(&id) {
            c.writes += 1;
        }
        let tag = qname
            .as_ref()
            .map_or_else(|| name.to_owned(), QName::to_string);
        let audit = self.audit.sender().map(|tx| {
            let line = if queued {
                json!({"time": "", "token": token.name, "tag": tag, "old": old, "value": value})
            } else {
                // refused: shortened, so a client cannot fill the disk through the audit log
                let tag = clip(&Json::String(tag.clone()));
                json!({"time": "", "token": token.name, "tag": tag, "old": old, "value": clip(value)})
            };
            (tx, line)
        });
        let tx = self.tx.clone();
        let done_msg = WriteDone {
            client: id,
            token: token.clone(),
            reply_to,
            qname: qname.clone(),
            name: name.to_owned(),
            momentary,
            queued,
            result: WriteResult::failed("", WriteErrorKind::Busy),
        };
        let done = move |result: WriteResult| {
            if let Some((audit_tx, mut line)) = audit {
                line["time"] = json!(iso_now());
                line["ok"] = json!(result.ok);
                line["error"] = json!(result.error);
                line["kind"] = json!(result.kind);
                if let Some(m) = momentary {
                    line["momentary"] = json!(m.as_str());
                }
                let _ = audit_tx.send(line.to_string());
            }
            let _ = tx.send(Msg::WriteDone(Box::new(WriteDone { result, ..done_msg })));
        };
        match (checked, &qname) {
            (Ok(converted), Some(q)) => {
                self.shared.writes.fetch_add(1, Ordering::Relaxed);
                match self.worker(&q.plc) {
                    Some(worker) => worker.write(&q.tag, converted, Box::new(done)),
                    None => done(WriteResult::failed("unknown PLC", BAD_REQUEST)),
                }
                (qname, true)
            }
            (Err(result), _) => {
                done(result);
                (qname, false)
            }
            (Ok(_), None) => (qname, false), // never: a checked write has a tag
        }
    }

    /// (the tag, its old value, the driver value or the rejection) of a write.
    fn check_write(
        &self,
        token: &TokenConfig,
        name: &str,
        value: &Json,
        momentary: bool,
    ) -> (Option<QName>, Json, Result<ciplink::Value, WriteResult>) {
        let Qualified { qname, sent } = match self.qualify(name) {
            Ok(q) => q,
            Err(err) => return (None, Json::Null, Err(self.reject(&err, BAD_REQUEST))),
        };
        let fail = |old: Json, error: &str, kind: WriteErrorKind| {
            (Some(qname.clone()), old, Err(self.reject(error, kind)))
        };
        if value.is_null() {
            return fail(Json::Null, "missing value", BAD_REQUEST.into());
        }
        if sent.contains('{') {
            // X{1} would match other rules than X: no min/max or writable bypass by spelling
            return fail(
                Json::Null,
                "element counts are not allowed in writes",
                BAD_REQUEST.into(),
            );
        }
        let worker = self.worker(&qname.plc);
        let old = worker
            .and_then(|w| w.snapshot(&qname.tag))
            .map_or(Json::Null, |e| e.value);
        let type_info = worker.map(|w| w.type_info(&qname.tag)).unwrap_or_default();
        let s7 = self
            .shared
            .config
            .plcs
            .get(&qname.plc)
            .is_some_and(|p| matches!(p.protocol.as_str(), "s7plus" | "s7"));
        // written by name, a Logix array takes one value at element 0: its rules would be skipped. The S7 drivers
        // write a list to the whole array (or refuse it), checked against the array's settings.
        if type_info.dims.is_some() && !(s7 && value.is_array()) {
            return fail(old, "write an element of the array", BAD_REQUEST.into());
        }
        if momentary && type_info.type_.as_deref().is_some_and(|t| t != "BOOL") {
            return fail(
                old,
                "momentary needs a BOOL tag or a bit",
                BAD_REQUEST.into(),
            );
        }
        if !Self::allowed(
            token,
            &[
                &QName::new(qname.plc.as_str(), sent.as_str()).to_string(),
                &qname.to_string(),
            ],
        ) {
            return fail(old, "not allowed", WriteErrorKind::NotAllowed);
        }
        let rule = self.shared.rules.effective(&qname.plc, &qname.tag);
        if !truthy(rule.get("writable")) {
            return fail(old, "not writable", WriteErrorKind::NotWritable);
        }
        let bound = |key: &str| rule.get(key).and_then(Json::as_f64);
        if !in_range(value, bound("min"), bound("max")) {
            return fail(old, "out of range", WriteErrorKind::OutOfRange);
        }
        let float = matches!(type_info.type_.as_deref(), Some("REAL" | "LREAL"));
        match from_json(value) {
            Some(converted) if float => (Some(qname), old, Ok(special_floats(converted))),
            Some(converted) => (Some(qname), old, Ok(converted)),
            // a null inside a list or struct ([null], {"x": null}) has no PLC value
            None => fail(
                old,
                "null is not a value",
                ciplink::ErrorKind::BadValue.into(),
            ),
        }
    }

    fn write_done(&mut self, done: WriteDone) {
        let WriteDone {
            client,
            token,
            reply_to,
            qname,
            name,
            momentary,
            queued,
            result,
        } = done;
        if queued && let Some(c) = self.clients.get_mut(&client) {
            c.writes = c.writes.saturating_sub(1);
        }
        if let Some(m) = momentary.filter(|m| m.is_release())
            && let Some(qname) = qname
        {
            // a release the PLC never got is sent again (not one refused before it was queued)
            if !queued || result.ok || result.kind.is_some_and(WriteErrorKind::is_final) {
                self.owed.remove(&qname);
            } else {
                let connected = self
                    .worker(&qname.plc)
                    .is_some_and(|w| w.state() == PlcState::Connected);
                self.owed.insert(qname.clone(), (token, client, name, m));
                if connected {
                    // refused while connected (ciplink's reload backoff): no connect comes to resend it
                    self.later(RETRY_DELAY, Msg::Resend(qname));
                }
            }
        }
        if let (Some(reply_to), Some(c)) = (reply_to, self.clients.get(&client)) {
            c.sink.write_done(reply_to, &result);
        }
    }

    /// Writes an owed release again; left owed while the PLC is not connected (sent on connect), and dropped if
    /// the tag was pressed again meanwhile.
    fn resend(&mut self, qname: &QName) {
        if self
            .worker(&qname.plc)
            .is_none_or(|w| w.state() != PlcState::Connected)
        {
            return;
        }
        let Some((token, client, name, momentary)) = self.owed.get(qname).cloned() else {
            return;
        };
        if !self.clients.values().any(|c| c.pressed.contains_key(qname)) {
            // still owed while it is submitted, so it skips max_writes_per_session
            self.submit(
                &token,
                client,
                None,
                &name,
                &json!(false),
                Some(momentary),
                None,
            );
        }
        self.owed.remove(qname);
    }

    /// Refreshes the watchdog of a pressed button; ignored if it is not pressed.
    pub fn hold(&mut self, id: ClientId, name: &str) {
        let Ok(Qualified { qname, .. }) = self.qualify(name) else {
            return;
        };
        let pressed = self
            .clients
            .get(&id)
            .and_then(|c| c.pressed.get(&qname))
            .map(|(_, name)| name.clone());
        if let Some(name) = pressed {
            self.arm(id, &qname, &name);
        }
    }

    fn arm(&mut self, id: ClientId, qname: &QName, name: &str) {
        self.generation += 1;
        let generation = self.generation;
        let Some(client) = self.clients.get_mut(&id) else {
            return;
        };
        client.pressed.shift_remove(qname); // held again: last, as the Python dict re-insert
        client
            .pressed
            .insert(qname.clone(), (generation, name.to_owned()));
        let delay = Duration::from_millis(self.shared.config.momentary_timeout_ms);
        self.later(delay, Msg::Timeout(id, qname.clone(), generation));
    }

    fn disarm(&mut self, id: ClientId, qname: &QName) {
        if let Some(client) = self.clients.get_mut(&id) {
            client.pressed.shift_remove(qname);
        }
    }

    fn timeout(&mut self, id: ClientId, qname: &QName, generation: u64) {
        let Some(client) = self.clients.get_mut(&id) else {
            return;
        };
        if client
            .pressed
            .get(qname)
            .is_none_or(|(g, _)| *g != generation)
        {
            return; // released, or held again since
        }
        let Some((_, name)) = client.pressed.shift_remove(qname) else {
            return;
        };
        let token = client.token.clone();
        self.shared
            .momentary_timeouts
            .fetch_add(1, Ordering::Relaxed);
        self.submit(
            &token,
            id,
            None,
            &name,
            &json!(false),
            Some(Momentary::Timeout),
            None,
        );
    }
}

/// How much of a refused write's tag and value the audit log keeps.
const AUDIT_CLIP: usize = 256;

/// The value, or past [`AUDIT_CLIP`] bytes of JSON its first ones as a string ending in `...`.
fn clip(value: &Json) -> Json {
    let text = match value {
        Json::String(s) => s.clone(),
        other => other.to_string(),
    };
    match text.char_indices().nth(AUDIT_CLIP) {
        Some((end, _)) if text.len() > AUDIT_CLIP => json!(format!("{}...", &text[..end])),
        _ => value.clone(),
    }
}

#[cfg(test)]
#[path = "tagservice_tests.rs"]
mod tagservice_tests;

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert!(in_range(&json!(5), Some(0.0), Some(10.0)));
        assert!(!in_range(&json!(11), Some(0.0), Some(10.0)));
        assert!(!in_range(&json!({"a": [1, 20]}), None, Some(10.0)));
        assert!(in_range(&json!(true), Some(5.0), None));
        assert!(in_range(&json!("x"), Some(5.0), None));
        assert!(!in_range(&json!("Infinity"), None, Some(10.0)));
        assert!(in_range(&json!("Infinity"), Some(0.0), None));
        assert!(!in_range(&json!(["NaN"]), Some(0.0), None));
    }

    #[test]
    fn clipped_audit_values() {
        assert_eq!(clip(&json!([1, 2])), json!([1, 2]));
        let long = "x".repeat(1000);
        assert_eq!(
            clip(&json!(long)),
            json!(format!("{}...", &long[..AUDIT_CLIP]))
        );
        let list = json!(vec![1; 1000]);
        assert!(clip(&list).as_str().unwrap().ends_with("1,1..."));
    }

    #[test]
    fn secrets_compare() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
        assert!(!constant_time_eq(b"", b"a"));
    }
}
