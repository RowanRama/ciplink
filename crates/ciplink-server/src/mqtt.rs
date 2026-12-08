//! The MQTT publisher (`[mqtt]`): a northbound protocol on the [`TagService`] that publishes the configured tags
//! to a broker, as an Eclipse Sparkplug B edge node (`crate::sparkplug`) or as plain JSON (a retained topic per
//! tag). It is one client of the service: its [`Sink`] feeds a task that owns the MQTT connection.
//!
//! Two tasks: `poll` drives rumqttc's event loop (connects, reconnects with a new bdSeq in the will) and tells the
//! publisher when the connection comes and goes and what commands arrive; `run` turns the service's values,
//! types and PLC states into messages, and Sparkplug commands into rebirths and writes.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use indexmap::IndexMap;
use rumqttc::{
    AsyncClient, Event, EventLoop, Incoming, LastWill, MqttOptions, Outgoing, QoS,
    TlsConfiguration, Transport,
};
use serde_json::{Value as Json, json};
use tokio::sync::mpsc;

use crate::config::{MqttConfig, MqttMode, TokenConfig};
use crate::kinds::PlcState;
use crate::server::AppState;
use crate::sparkplug::{self, Command, Edge, Out};
use crate::tagservice::{Msg, Sink, TagInfo, TagService, Update};
use crate::values::now_ms;
use crate::worker::WriteResult;

/// Before connecting again after the broker went away or refused.
const RECONNECT_DELAY: Duration = Duration::from_secs(2);
/// How long a stop waits for the goodbye (NDEATH) to go out.
pub(crate) const STOP_TIMEOUT: Duration = Duration::from_secs(3);
/// The subscription key of the publisher's tags.
const KEY: &str = "mqtt";
/// How often JSON messages the client's full queue refused are tried again.
const RETRY: Duration = Duration::from_millis(100);

/// The rumqttc options of the config: broker, client id, credentials, keep-alive and TLS.
pub fn options(cfg: &MqttConfig) -> Result<MqttOptions, String> {
    let mut options = MqttOptions::new(&cfg.client_id, &cfg.host, cfg.port);
    options
        .set_keep_alive(Duration::from_secs(cfg.keep_alive_s))
        .set_clean_session(true)
        // a DBIRTH of many tags is large; commands are small
        .set_max_packet_size(1 << 20, 64 << 20);
    if let Some(user) = &cfg.username {
        options.set_credentials(user, cfg.password.clone().unwrap_or_default());
    }
    if cfg.tls {
        let tls = TlsConfiguration::Rustls(Arc::new(tls_config(cfg)?));
        options.set_transport(Transport::tls_with_config(tls));
    }
    Ok(options)
}

/// TLS to the broker: its certificate must chain to `ca_file`, or to the system's roots without one.
fn tls_config(cfg: &MqttConfig) -> Result<rustls::ClientConfig, String> {
    use rustls::pki_types::CertificateDer;
    use rustls::pki_types::pem::PemObject;
    let mut roots = rustls::RootCertStore::empty();
    match &cfg.ca_file {
        Some(path) => {
            let certs = CertificateDer::pem_file_iter(path)
                .and_then(Iterator::collect::<Result<Vec<_>, _>>)
                .map_err(|e| format!("mqtt.ca_file {}: {e}", path.display()))?;
            if certs.is_empty() {
                return Err(format!(
                    "mqtt.ca_file {}: no certificate in it",
                    path.display()
                ));
            }
            for cert in certs {
                roots
                    .add(cert)
                    .map_err(|e| format!("mqtt.ca_file {}: {e}", path.display()))?;
            }
        }
        None => {
            for cert in rustls_native_certs::load_native_certs().certs {
                let _ = roots.add(cert);
            }
        }
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map(|b| b.with_root_certificates(roots).with_no_client_auth())
        .map_err(|e| format!("mqtt TLS: {e}"))
}

// ------------------------------------------------------------------------------------------------ the sink

/// What the service tells the publisher.
enum Ev {
    Values(Vec<(String, Arc<Update>)>),
    Info(Vec<(String, TagInfo)>),
    Status(Vec<(String, PlcState)>),
    Written(Json, WriteResult),
}

struct MqttSink(mpsc::UnboundedSender<Ev>);

impl Sink for MqttSink {
    fn values(&self, updates: Vec<(String, Arc<Update>)>) {
        let _ = self.0.send(Ev::Values(updates));
    }

    fn info(&self, info: Vec<(String, TagInfo)>) {
        let _ = self.0.send(Ev::Info(info));
    }

    fn status(&self, states: &[(String, PlcState)]) {
        let _ = self.0.send(Ev::Status(states.to_vec()));
    }

    fn meta(&self, _plc: &str) {} // the info that follows a reload carries the new types

    fn write_done(&self, reply_to: Json, result: &WriteResult) {
        let _ = self.0.send(Ev::Written(reply_to, result.clone()));
    }
}

// ------------------------------------------------------------------------------------------------ the modes

/// Plain JSON: `<prefix>/<plc>/<tag>` retained `{"value", "quality", "t", "error"}`; `<prefix>/status` is
/// `online`, or `offline` (the will).
struct JsonMode {
    prefix: String,
    qos: u8,
    names: Vec<String>,
    /// the latest message of each tag, sent again on reconnect
    last: IndexMap<String, Out>,
}

/// `<prefix>/status`: `online` or `offline`.
fn json_status(prefix: &str, status: &str) -> Out {
    Out {
        topic: format!("{prefix}/status"),
        payload: status.as_bytes().to_vec(),
        qos: 1,
        retain: true,
    }
}

impl JsonMode {
    fn values(&mut self, updates: &[(String, Arc<Update>)]) -> Vec<Out> {
        let mut outs = Vec::new();
        for (name, update) in updates {
            let e = &update.entry;
            let payload =
                json!({"value": e.value, "quality": e.quality, "t": e.t, "error": e.error});
            let out = Out {
                topic: format!("{}/{name}", self.prefix),
                payload: payload.to_string().into_bytes(),
                qos: self.qos,
                retain: true,
            };
            self.last.insert(name.clone(), out.clone());
            outs.push(out);
        }
        outs
    }
}

enum Mode {
    Sparkplug(Edge),
    Json(JsonMode),
}

impl Mode {
    fn new(cfg: &MqttConfig) -> Self {
        match cfg.mode {
            MqttMode::Sparkplug => Mode::Sparkplug(Edge::new(
                &cfg.group_id,
                &cfg.edge_node_id,
                cfg.qos,
                &cfg.tags,
            )),
            MqttMode::Json => Mode::Json(JsonMode {
                prefix: cfg.topic_prefix.clone(),
                qos: cfg.qos,
                names: cfg.tags.iter().map(|(p, t)| format!("{p}/{t}")).collect(),
                last: IndexMap::new(),
            }),
        }
    }

    fn names(&self) -> Vec<String> {
        match self {
            Mode::Sparkplug(edge) => edge.names(),
            Mode::Json(json) => json.names.clone(),
        }
    }

    /// The goodbye of a connection: the will, and what a clean stop publishes.
    fn death(&self, bd_seq: u64) -> Out {
        match self {
            Mode::Sparkplug(edge) => edge.death(bd_seq, now_ms()),
            Mode::Json(json) => json_status(&json.prefix, "offline"),
        }
    }

    fn connected(&mut self, bd_seq: u64) -> Vec<Out> {
        match self {
            Mode::Sparkplug(edge) => edge.connected(bd_seq, now_ms()),
            Mode::Json(json) => {
                // the values first: `online` says the retained topics are current again
                let mut outs: Vec<Out> = json.last.values().cloned().collect();
                outs.push(json_status(&json.prefix, "online"));
                outs
            }
        }
    }

    fn disconnected(&mut self) {
        if let Mode::Sparkplug(edge) = self {
            edge.disconnected();
        }
    }

    fn event(&mut self, ev: Ev) -> Vec<Out> {
        match (self, ev) {
            (Mode::Sparkplug(edge), Ev::Values(updates)) => edge.values(&updates, now_ms()),
            (Mode::Sparkplug(edge), Ev::Info(info)) => edge.info(&info, now_ms()),
            (Mode::Sparkplug(edge), Ev::Status(states)) => edge.status(&states, now_ms()),
            (Mode::Json(json), Ev::Values(updates)) => json.values(&updates),
            (_, Ev::Written(name, result)) => {
                if !result.ok {
                    let error = result.error.unwrap_or_default();
                    log::warn!("mqtt: DCMD write of {name} failed: {error}");
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }
}

// ------------------------------------------------------------------------------------------------ the tasks

/// What the event loop tells the publisher.
enum Net {
    /// Connected with this bdSeq in the will.
    Up(u64),
    /// The connection was lost.
    Down,
    /// A message on a subscribed topic: topic, payload, and whether the broker delivered it as retained.
    Publish(String, Vec<u8>, bool),
}

fn qos(q: u8) -> QoS {
    if q == 0 {
        QoS::AtMostOnce
    } else {
        QoS::AtLeastOnce
    }
}

fn last_will(out: Out) -> LastWill {
    LastWill::new(out.topic, out.payload, qos(out.qos), out.retain)
}

/// The publisher's broker link, for `/stats`, `/metrics` and `/status`.
#[derive(Default)]
pub struct MqttStats {
    /// Connected to the broker now.
    pub connected: AtomicBool,
    /// Connections made (each a new session, NBIRTH and bdSeq).
    pub connects: AtomicU64,
    /// Connections lost.
    pub disconnects: AtomicU64,
    /// Messages not sent (the client's queue was full, or the link down).
    pub publish_errors: AtomicU64,
    /// Why the link last failed (a lost connection or a failed connect), None before any failure.
    pub last_error: Mutex<Option<String>>,
}

impl MqttStats {
    fn failed(&self, error: String) {
        self.connected.store(false, Ordering::Relaxed);
        *self
            .last_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(error);
    }

    /// The last error, as `/stats` shows it.
    pub fn last_error(&self) -> Option<String> {
        self.last_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// Drives the MQTT connection: each connect carries the goodbye of its bdSeq (0 to 255, one more each time) as
/// its will.
async fn poll(
    mut eventloop: EventLoop,
    will: impl Fn(u64) -> Out + Send,
    net: mpsc::UnboundedSender<Net>,
    stats: Arc<crate::tagservice::Shared>,
) {
    let stats = &stats.mqtt;
    let mut bd_seq = 0u64;
    let mut up = false;
    eventloop
        .mqtt_options
        .set_last_will(last_will(will(bd_seq)));
    loop {
        match eventloop.poll().await {
            Ok(Event::Incoming(Incoming::ConnAck(_))) => {
                log::info!("mqtt: connected to the broker");
                up = true;
                stats.connected.store(true, Ordering::Relaxed);
                stats.connects.fetch_add(1, Ordering::Relaxed);
                let _ = net.send(Net::Up(bd_seq));
            }
            Ok(Event::Incoming(Incoming::Publish(p))) => {
                let _ = net.send(Net::Publish(p.topic, p.payload.to_vec(), p.retain));
            }
            Ok(Event::Outgoing(Outgoing::Disconnect)) => return,
            Ok(_) => {}
            Err(err) => {
                stats.failed(err.to_string());
                if up {
                    log::warn!("mqtt: connection lost: {err}");
                    stats.disconnects.fetch_add(1, Ordering::Relaxed);
                    let _ = net.send(Net::Down);
                } else {
                    log::warn!("mqtt: cannot connect to the broker: {err}");
                }
                up = false;
                if net.is_closed() {
                    return;
                }
                tokio::time::sleep(RECONNECT_DELAY).await;
                // what was queued for the lost connection is dropped on the new (clean) session
                eventloop.clean();
                bd_seq = (bd_seq + 1) % 256;
                eventloop
                    .mqtt_options
                    .set_last_will(last_will(will(bd_seq)));
            }
        }
    }
}

/// Queues the messages without waiting, so a lost connection is always seen before the queue is cleaned.
fn publish(client: &AsyncClient, out: &Out) -> bool {
    client
        .try_publish(&out.topic, qos(out.qos), out.retain, out.payload.clone())
        .is_ok()
}

/// What the client's full queue refused. In Sparkplug mode a refused message is a gap in seq, which the host
/// answers with a rebirth request, so nothing is kept. In JSON mode the newest refused message of each topic is
/// kept and tried again (a retained topic must not keep an old value), and `<prefix>/status` `online` waits until
/// no value is waiting.
struct Outbox {
    /// JSON mode: the status topic; None in Sparkplug mode (nothing kept)
    status: Option<String>,
    unsent: IndexMap<String, Out>,
}

impl Outbox {
    fn new(cfg: &MqttConfig) -> Self {
        Outbox {
            status: (cfg.mode == MqttMode::Json).then(|| format!("{}/status", cfg.topic_prefix)),
            unsent: IndexMap::new(),
        }
    }

    /// Publishes `outs` in order, keeping what is refused (JSON mode).
    fn send(&mut self, outs: Vec<Out>, stats: &MqttStats, publish: &mut impl FnMut(&Out) -> bool) {
        for out in outs {
            let Some(status) = &self.status else {
                if !publish(&out) {
                    stats.publish_errors.fetch_add(1, Ordering::Relaxed);
                    log::warn!("mqtt: not sent (queue full): {}", out.topic);
                }
                continue;
            };
            // a newer message replaces the one waiting; the status waits for every value
            self.unsent.shift_remove(&out.topic);
            if out.topic == *status && !self.unsent.is_empty() {
                self.unsent.insert(out.topic.clone(), out);
            } else if !publish(&out) {
                stats.publish_errors.fetch_add(1, Ordering::Relaxed);
                log::warn!("mqtt: not sent yet (queue full): {}", out.topic);
                self.unsent.insert(out.topic.clone(), out);
            }
        }
    }

    /// Tries the waiting messages again, values first, until the queue refuses one.
    fn retry(&mut self, publish: &mut impl FnMut(&Out) -> bool) {
        let Some(status) = &self.status else { return };
        let mut waiting = std::mem::take(&mut self.unsent);
        if let Some(s) = waiting.shift_remove(status) {
            waiting.insert(s.topic.clone(), s);
        }
        let mut full = false;
        for (topic, out) in waiting {
            let held = topic == *status && !self.unsent.is_empty();
            if full || held || !publish(&out) {
                full |= !held;
                self.unsent.insert(topic, out);
            }
        }
    }
}

/// The publisher of the config's `[mqtt]` table, until the server stops: it says goodbye (NDEATH, or `offline`)
/// and disconnects.
pub(crate) async fn run(state: AppState, options: MqttOptions) {
    let Some(cfg) = state.shared.config.mqtt.clone() else {
        return;
    };
    let id = state.next_id.fetch_add(1, Ordering::Relaxed);
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let sink: Arc<dyn Sink> = Arc::new(MqttSink(ev_tx));
    let mut mode = Mode::new(&cfg);
    if let Mode::Sparkplug(edge) = &mut mode {
        let s7: Vec<&str> = state
            .shared
            .config
            .plcs
            .values()
            .filter(|p| matches!(p.protocol.as_str(), "s7plus" | "s7"))
            .map(|p| p.name.as_str())
            .collect();
        edge.integer_words(&s7);
    }
    let names = mode.names();
    let token = cfg
        .write_token
        .as_ref()
        .and_then(|t| state.shared.config.tokens.get(t).cloned())
        .unwrap_or_else(|| TokenConfig {
            name: KEY.into(),
            ..TokenConfig::default()
        });
    let open = move |service: &mut TagService| {
        service.open(id, token, Arc::clone(&sink));
        sink.status(&service.states()); // the states before any change it is told of
        if let Err(err) = service.subscribe(id, KEY, Some(&names), 1, None) {
            log::error!("mqtt: {err}");
        }
    };
    if state.tx.send(Msg::Call(Box::new(open))).is_err() {
        return;
    }

    let (client, eventloop) = AsyncClient::new(options, 256);
    let (net_tx, mut net_rx) = mpsc::unbounded_channel();
    let (group, node, prefix) = (
        cfg.group_id.clone(),
        cfg.edge_node_id.clone(),
        cfg.topic_prefix.clone(),
    );
    let sparkplug = cfg.mode == MqttMode::Sparkplug;
    let goodbye = move |bd| {
        if sparkplug {
            sparkplug::ndeath(&group, &node, bd, now_ms())
        } else {
            json_status(&prefix, "offline")
        }
    };
    let poller = tokio::spawn(poll(eventloop, goodbye, net_tx, Arc::clone(&state.shared)));
    let stats = &state.shared.mqtt;

    let mut closing = state.closing.clone();
    let mut bd_seq = None;
    let mut outbox = Outbox::new(&cfg);
    let mut try_send = |out: &Out| publish(&client, out);
    loop {
        let waiting = bd_seq.is_some() && !outbox.unsent.is_empty();
        tokio::select! {
            _ = async { let _ = closing.wait_for(|c| *c).await; } => break,
            () = tokio::time::sleep(RETRY), if waiting => outbox.retry(&mut try_send),
            Some(ev) = ev_rx.recv() => {
                let outs = mode.event(ev);
                if bd_seq.is_some() {
                    outbox.send(outs, stats, &mut try_send);
                }
            }
            Some(net) = net_rx.recv() => match net {
                Net::Up(bd) => {
                    bd_seq = Some(bd);
                    if let Mode::Sparkplug(edge) = &mode {
                        // commands first, so none sent in reply to the births is missed
                        let _ = client.try_subscribe(edge.topic("NCMD", None), QoS::AtLeastOnce);
                        if cfg.write_token.is_some() {
                            let dcmd = edge.topic("DCMD", None) + "/+";
                            let _ = client.try_subscribe(dcmd, QoS::AtLeastOnce);
                        }
                    }
                    // the replay supersedes what waited for the lost connection
                    outbox.unsent.clear();
                    let outs = mode.connected(bd);
                    outbox.send(outs, stats, &mut try_send);
                }
                Net::Down => {
                    bd_seq = None;
                    mode.disconnected();
                }
                Net::Publish(topic, _, true) => {
                    // a command someone left retained is replayed at every subscribe: never act on it
                    log::warn!("mqtt: retained command on {topic} ignored");
                }
                Net::Publish(topic, payload, false) => {
                    let Mode::Sparkplug(edge) = &mut mode else { continue };
                    match edge.command(&topic, &payload, now_ms()) {
                        Command::Rebirth(outs) => {
                            log::info!("mqtt: rebirth requested");
                            outbox.send(outs, stats, &mut try_send);
                        }
                        Command::Writes(writes) if cfg.write_token.is_some() => {
                            for (name, value) in writes {
                                let write = move |service: &mut TagService| {
                                    service.write(id, Some(json!(name)), &name, &value, None);
                                };
                                let _ = state.tx.send(Msg::Call(Box::new(write)));
                            }
                        }
                        _ => {}
                    }
                }
            },
            else => break,
        }
    }
    let abort = poller.abort_handle();
    match bd_seq {
        Some(bd) => {
            // the goodbye goes whatever still waits
            if !publish(&client, &mode.death(bd)) {
                stats.publish_errors.fetch_add(1, Ordering::Relaxed);
            }
            let _ = client.try_disconnect();
            if tokio::time::timeout(STOP_TIMEOUT, poller).await.is_err() {
                abort.abort();
            }
        }
        None => abort.abort(),
    }
    let _ = state.tx.send(Msg::Close(id));
}

#[cfg(test)]
#[path = "mqtt_tests.rs"]
mod mqtt_tests;
