//! The OPC UA protocol state on the session core (`OpcUa`) and the public driver (`OpcUaDriver`).
//!
//! async-opcua is async (tokio): each driver owns a small runtime (one worker thread) that runs the library's
//! session event loop (secure channel, keep-alive, publish requests, reconnect with session reactivation) and
//! the data change callbacks. The session thread blocks on the runtime for each request, so the public API is
//! the same blocking-plus-handles API as the other drivers.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use async_opcua::client::{
    ClientBuilder, IdentityToken, MonitoredItemMap, OnSubscriptionNotificationCore, Password,
    Session, SessionPollResult,
};
use async_opcua::crypto::SecurityPolicy as UaPolicy;
use async_opcua::types::{
    AttributeId, BrowseDescription, BrowseDirection, BrowseResultMask, ByteString,
    DataChangeNotification, DataValue, EndpointDescription, ExtensionObject, MessageSecurityMode,
    MonitoredItemCreateRequest, MonitoringMode, MonitoringParameters, NodeClass, NodeId,
    NotificationMessage, ReadValueId, ReferenceTypeId, StatusCode, TimestampsToReturn,
    UserTokenPolicy, VariableId, Variant, VariantScalarTypeId, WriteValue,
};
use futures_util::{Stream, StreamExt};
use tokio::runtime::Runtime;
use tokio::sync::{oneshot, watch};

use super::values::{self, builtin, comm_error, decode, encode, status_error, status_text};
use crate::cip::TagResult;
use crate::session::{
    LinkWatch, Protocol, Session as Core, SessionOptions, SubShared, SubscribeOptions,
    Subscription, Traffic,
};
use crate::{CommKind, Error, ErrorKind, Result, TagError, Value};

/// The OPC UA port.
pub const DEFAULT_PORT: u16 = 4840;
/// How long a background reconnect attempt waits for the library's own reconnect.
const REOPEN_WAIT: Duration = Duration::from_secs(1);
/// Data types of written nodes kept at most; the cache starts over when full.
const TYPES_CAP: usize = 100_000;
/// Missed notification messages asked for again at most, after a lost connection.
const MAX_REPUBLISH: u32 = 100;
/// How long the server keeps a subscription without a client at least (its lifetime): an outage shorter than
/// this loses no subscription.
const SUB_LIFETIME: Duration = Duration::from_secs(60);

/// The security policy of the endpoint. JSON: its OPC UA name (`"None"`, `"Basic256Sha256"`,
/// `"Aes128_Sha256_RsaOaep"`, `"Aes256_Sha256_RsaPss"`).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum SecurityPolicy {
    /// No security (mode `None` only).
    #[default]
    None,
    /// Basic256Sha256.
    Basic256Sha256,
    /// Aes128_Sha256_RsaOaep.
    #[serde(rename = "Aes128_Sha256_RsaOaep")]
    Aes128Sha256RsaOaep,
    /// Aes256_Sha256_RsaPss.
    #[serde(rename = "Aes256_Sha256_RsaPss")]
    Aes256Sha256RsaPss,
}

impl SecurityPolicy {
    /// The OPC UA name, e.g. `"Basic256Sha256"`.
    pub fn as_str(self) -> &'static str {
        match self {
            SecurityPolicy::None => "None",
            SecurityPolicy::Basic256Sha256 => "Basic256Sha256",
            SecurityPolicy::Aes128Sha256RsaOaep => "Aes128_Sha256_RsaOaep",
            SecurityPolicy::Aes256Sha256RsaPss => "Aes256_Sha256_RsaPss",
        }
    }

    fn ua(self) -> UaPolicy {
        match self {
            SecurityPolicy::None => UaPolicy::None,
            SecurityPolicy::Basic256Sha256 => UaPolicy::Basic256Sha256,
            SecurityPolicy::Aes128Sha256RsaOaep => UaPolicy::Aes128Sha256RsaOaep,
            SecurityPolicy::Aes256Sha256RsaPss => UaPolicy::Aes256Sha256RsaPss,
        }
    }
}

impl FromStr for SecurityPolicy {
    type Err = Error;

    /// The OPC UA name, any case, with or without the underscores.
    fn from_str(s: &str) -> Result<Self> {
        let key = s.replace('_', "").to_ascii_lowercase();
        Ok(match key.as_str() {
            "none" => SecurityPolicy::None,
            "basic256sha256" => SecurityPolicy::Basic256Sha256,
            "aes128sha256rsaoaep" => SecurityPolicy::Aes128Sha256RsaOaep,
            "aes256sha256rsapss" => SecurityPolicy::Aes256Sha256RsaPss,
            _ => {
                return Err(Error::request(format!(
                    "Unknown OPC UA security policy {s:?}: None, Basic256Sha256, Aes128_Sha256_RsaOaep or \
                     Aes256_Sha256_RsaPss"
                )));
            }
        })
    }
}

/// The message security mode of the endpoint. JSON: `"None"`, `"Sign"` or `"SignAndEncrypt"`.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum SecurityMode {
    /// No security.
    #[default]
    None,
    /// Messages are signed.
    Sign,
    /// Messages are signed and encrypted.
    SignAndEncrypt,
}

impl SecurityMode {
    /// `"None"`, `"Sign"` or `"SignAndEncrypt"`.
    pub fn as_str(self) -> &'static str {
        match self {
            SecurityMode::None => "None",
            SecurityMode::Sign => "Sign",
            SecurityMode::SignAndEncrypt => "SignAndEncrypt",
        }
    }

    fn ua(self) -> MessageSecurityMode {
        match self {
            SecurityMode::None => MessageSecurityMode::None,
            SecurityMode::Sign => MessageSecurityMode::Sign,
            SecurityMode::SignAndEncrypt => MessageSecurityMode::SignAndEncrypt,
        }
    }
}

impl FromStr for SecurityMode {
    type Err = Error;

    /// `None`, `Sign` or `SignAndEncrypt`, any case.
    fn from_str(s: &str) -> Result<Self> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "none" => SecurityMode::None,
            "sign" => SecurityMode::Sign,
            "signandencrypt" => SecurityMode::SignAndEncrypt,
            _ => {
                return Err(Error::request(format!(
                    "Unknown OPC UA security mode {s:?}: None, Sign or SignAndEncrypt"
                )));
            }
        })
    }
}

/// Options of an [`OpcUaDriver`]: start from [`OpcUaOptions::default`] and change what differs, with the
/// `with_*` builders or by setting the fields. JSON: an object of these fields (paths as strings, `timeout` in
/// seconds), missing ones default; the password is never serialized.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct OpcUaOptions {
    /// Security policy of the endpoint. Default None.
    pub security_policy: SecurityPolicy,
    /// Security mode of the endpoint. Default None.
    pub security_mode: SecurityMode,
    /// User name of a username/password identity; None is anonymous (the default).
    pub username: Option<String>,
    /// Password of the username identity.
    #[serde(skip_serializing)]
    pub password: Option<String>,
    /// The client's application instance certificate (DER or PEM), absolute or relative to `pki_dir`. None (the
    /// default) creates a self-signed one in `pki_dir` on first use.
    pub certificate_path: Option<PathBuf>,
    /// The private key (PEM) of `certificate_path`; set both or neither.
    pub private_key_path: Option<PathBuf>,
    /// The PKI directory: the client's own certificate and key (`own/`, `private/`) and the trusted and rejected
    /// server certificates (`trusted/`, `rejected/`). None (the default) is a per-user directory:
    /// `%LOCALAPPDATA%\ciplink\opcua-pki` on Windows, `$XDG_DATA_HOME/ciplink/opcua-pki` (else
    /// `~/.local/share/ciplink/opcua-pki`) elsewhere.
    pub pki_dir: Option<PathBuf>,
    /// Development only: accept any server certificate unchecked (and remember it in `trusted/`), so anyone in
    /// the path can pose as the server. False (the default) requires the server certificate to be in
    /// `pki_dir/trusted` and valid (time, host name, application URI); an unknown one is refused and stored in
    /// `pki_dir/rejected`, from where moving it to `trusted/` trusts it. Security mode None has no certificate.
    pub trust_server_certs: bool,
    /// Timeout of each request, and of connecting. Default 10 s.
    #[serde(with = "crate::json::secs")]
    pub timeout: Duration,
}

impl Default for OpcUaOptions {
    fn default() -> Self {
        OpcUaOptions {
            security_policy: SecurityPolicy::None,
            security_mode: SecurityMode::None,
            username: None,
            password: None,
            certificate_path: None,
            private_key_path: None,
            pki_dir: None,
            trust_server_certs: false,
            timeout: Duration::from_secs(10),
        }
    }
}

impl fmt::Debug for OpcUaOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpcUaOptions")
            .field("security_policy", &self.security_policy)
            .field("security_mode", &self.security_mode)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "*****"))
            .field("certificate_path", &self.certificate_path)
            .field("private_key_path", &self.private_key_path)
            .field("pki_dir", &self.pki_dir)
            .field("trust_server_certs", &self.trust_server_certs)
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl OpcUaOptions {
    /// With this security policy and mode.
    pub fn with_security(mut self, policy: SecurityPolicy, mode: SecurityMode) -> Self {
        self.security_policy = policy;
        self.security_mode = mode;
        self
    }

    /// With a username/password identity (None user: anonymous).
    pub fn with_user(mut self, username: Option<String>, password: Option<String>) -> Self {
        self.username = username;
        self.password = password;
        self
    }

    /// With this client certificate and private key (None: a self-signed one in `pki_dir`).
    pub fn with_certificate(mut self, certificate: Option<PathBuf>, key: Option<PathBuf>) -> Self {
        self.certificate_path = certificate;
        self.private_key_path = key;
        self
    }

    /// With this PKI directory.
    pub fn with_pki_dir(mut self, pki_dir: Option<PathBuf>) -> Self {
        self.pki_dir = pki_dir;
        self
    }

    /// Accepting any server certificate (development only) or only trusted ones (the default).
    pub fn with_trust_server_certs(mut self, trust: bool) -> Self {
        self.trust_server_certs = trust;
        self
    }

    /// With this request timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

/// One child of a browsed node. JSON: an object of these fields.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct OpcUaNode {
    /// The NodeId, in the syntax reads take (`"ns=2;s=Line1.Speed"`, `"i=2253"`).
    pub node_id: String,
    /// The browse name (without its namespace index).
    pub browse_name: String,
    /// The display name.
    pub display_name: String,
    /// `"Object"`, `"Variable"`, `"Method"`, `"ObjectType"`, `"VariableType"`, `"ReferenceType"`,
    /// `"DataType"` or `"View"`.
    pub node_class: String,
    /// A variable's data type: the built-in type name (`"Double"`), else the data type's browse name
    /// (`"UtcTime"`, a structure's name), with `[]` per array dimension; None for other node classes.
    pub data_type: Option<String>,
}

// ------------------------------------------------------------------------------------------------ helpers

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn not_connected() -> Error {
    Error::comm(CommKind::NotConnected, "not connected")
}

fn failed(tag: &str, error: TagError) -> TagResult {
    TagResult {
        tag: tag.to_string(),
        value: None,
        data_type: None,
        error: Some(error),
    }
}

/// Whether a failed write request may have reached the server.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sent {
    /// Not sent: the client had no connection.
    No,
    /// The server answered with a service fault: nothing in the request was applied.
    Refused,
    /// Sent, or perhaps sent, and no answer: the writes may have been applied.
    Maybe,
}

fn sent(code: StatusCode) -> Sent {
    match code.sub_code().name() {
        "BadNotConnected" | "BadServerNotConnected" => Sent::No,
        "BadTooManyOperations"
        | "BadNothingToDo"
        | "BadServiceUnsupported"
        | "BadSessionIdInvalid"
        | "BadSessionNotActivated"
        | "BadSecureChannelIdInvalid"
        | "BadUserAccessDenied" => Sent::Refused,
        _ => Sent::Maybe,
    }
}

/// A write's error from the request's `error`.
fn write_error(error: &Error, message: String) -> TagError {
    TagError {
        comm: error.comm_kind(),
        ..TagError::new(message, ErrorKind::Comm)
    }
}

/// Sends `writes`, `max` per request (0: all in one), until `deadline`. Each write's outcome: the server's status
/// when it answered; else an error saying it may have been applied (its request was sent, or perhaps sent, and the
/// answer is missing), that the server refused the request, or that it was not sent (a request before it failed).
/// Err when nothing was applied: the first request was not sent or was refused.
async fn write_chunks(
    session: &Session,
    writes: &[WriteValue],
    max: usize,
    deadline: tokio::time::Instant,
) -> Result<Vec<std::result::Result<StatusCode, TagError>>> {
    let size = if max == 0 { writes.len() } else { max };
    let mut outcomes = Vec::with_capacity(writes.len());
    let mut stopped: Option<Error> = None;
    for chunk in writes.chunks(size) {
        if stopped.is_none() && tokio::time::Instant::now() >= deadline {
            stopped = Some(Error::comm(CommKind::Timeout, "OPC UA: no reply in time"));
        }
        if let Some(error) = &stopped {
            let not_sent = || Err(write_error(error, format!("not sent: {error}")));
            outcomes.extend(chunk.iter().map(|_| not_sent()));
            continue;
        }
        let (error, how) = match tokio::time::timeout_at(deadline, session.write(chunk)).await {
            Ok(Ok(statuses)) => {
                let answered = statuses.len().min(chunk.len());
                outcomes.extend(statuses.into_iter().take(answered).map(Ok));
                outcomes.extend(chunk[answered..].iter().map(|_| {
                    Err(TagError {
                        comm: Some(CommKind::Protocol),
                        ..TagError::new(
                            "OPC UA: the server gave no status for this write",
                            ErrorKind::Comm,
                        )
                    })
                }));
                continue;
            }
            Ok(Err(e)) => (comm_error(&e), sent(e.status())),
            Err(_) => (
                Error::comm(CommKind::Timeout, "OPC UA: no reply in time"),
                Sent::Maybe,
            ),
        };
        if outcomes.is_empty() && how != Sent::Maybe {
            return Err(error);
        }
        let message = match how {
            Sent::No => format!("not sent: {error}"),
            Sent::Refused => error.to_string(),
            Sent::Maybe => format!("{error} (the write may have been applied)"),
        };
        outcomes.extend(
            chunk
                .iter()
                .map(|_| Err(write_error(&error, message.clone()))),
        );
        stopped = Some(error);
    }
    Ok(outcomes)
}

fn read_id(node: &NodeId, attribute: AttributeId) -> ReadValueId {
    ReadValueId {
        node_id: node.clone(),
        attribute_id: attribute as u32,
        ..Default::default()
    }
}

/// A read value as a tag result: a bad status is the tag's error. An uncertain value (a gateway's last usable
/// value after it lost its PLC) keeps its value but is an error too, naming the status and the source time, so it is
/// never taken for a current reading.
fn result_of(tag: &str, dv: &DataValue) -> TagResult {
    let status = dv.status.unwrap_or(StatusCode::Good);
    if status.is_bad() {
        return failed(tag, status_error(status));
    }
    let uncertain = status.is_uncertain().then(|| {
        let since = dv
            .source_timestamp
            .map(|t| format!(", source time {}", t.to_rfc3339()))
            .unwrap_or_default();
        TagError::new(
            format!(
                "{}: the value may not be current{since}",
                status_text(status)
            ),
            ErrorKind::Device,
        )
    });
    match dv.value.as_ref().map(decode) {
        Some(Ok((value, data_type))) => TagResult {
            tag: tag.to_string(),
            value: Some(value),
            data_type: Some(data_type),
            error: uncertain,
        },
        Some(Err(e)) => failed(tag, e),
        None => failed(tag, TagError::new("no value", ErrorKind::Other)),
    }
}

/// A NodeId string: `ns=2;s=Line1.Speed`, `i=2258`, `ns=1;g=<guid>`, `ns=1;b=<base64>`, or with the namespace
/// URI instead of its index, `nsu=urn:example;s=Line1.Speed`.
async fn resolve(session: &Session, tag: &str) -> std::result::Result<NodeId, TagError> {
    let tag = tag.trim();
    let bad = || {
        TagError::new(
            format!(
                "Invalid NodeId {tag:?}: expected ns=<index>;<i|s|g|b>=<id>, <i|s|g|b>=<id> or \
                 nsu=<uri>;<i|s|g|b>=<id>"
            ),
            ErrorKind::BadRequest,
        )
    };
    if let Some(rest) = tag.strip_prefix("nsu=") {
        let (uri, id) = rest.split_once(';').ok_or_else(bad)?;
        let mut node: NodeId = id.parse().map_err(|_| bad())?;
        if id.starts_with("ns=") {
            return Err(bad());
        }
        node.namespace = session.get_namespace_index(uri).await.map_err(|e| {
            TagError::new(
                format!("namespace {uri:?}: {}", status_text(e.status())),
                ErrorKind::NotFound,
            )
        })?;
        return Ok(node);
    }
    tag.parse().map_err(|_| bad())
}

/// Resolves every tag: the nodes (with the tag's index) and the tags that failed.
async fn resolve_all(
    session: &Session,
    tags: &[String],
) -> (Vec<(usize, NodeId)>, Vec<(usize, TagResult)>) {
    let mut nodes = Vec::new();
    let mut failures = Vec::new();
    for (i, tag) in tags.iter().enumerate() {
        match resolve(session, tag).await {
            Ok(node) => nodes.push((i, node)),
            Err(e) => failures.push((i, failed(tag, e))),
        }
    }
    (nodes, failures)
}

/// Reads in requests of at most `max` nodes (the server's MaxNodesPerRead; 0: no limit).
async fn read_all(
    session: &Session,
    request: &[ReadValueId],
    max: usize,
) -> Result<Vec<DataValue>> {
    let mut values = Vec::with_capacity(request.len());
    for chunk in request.chunks(if max == 0 { request.len().max(1) } else { max }) {
        let part = session
            .read(chunk, TimestampsToReturn::Source, 0.0)
            .await
            .map_err(|e| comm_error(&e))?;
        values.extend(part);
    }
    Ok(values)
}

/// Reads the Value attribute of every tag: a result per tag that resolved and got a value, with its index.
async fn read_values(
    session: &Session,
    tags: &[String],
    max: usize,
) -> Result<Vec<(usize, TagResult)>> {
    let (nodes, mut items) = resolve_all(session, tags).await;
    if !nodes.is_empty() {
        let request: Vec<ReadValueId> = nodes
            .iter()
            .map(|(_, n)| read_id(n, AttributeId::Value))
            .collect();
        let values = read_all(session, &request, max).await?;
        for ((i, _), dv) in nodes.iter().zip(values) {
            items.push((*i, result_of(&tags[*i], &dv)));
        }
    }
    Ok(items)
}

/// One result per tag in order; a tag the server gave no result for is a protocol error.
fn in_order(tags: &[String], items: Vec<(usize, TagResult)>) -> Vec<TagResult> {
    let mut results: Vec<Option<TagResult>> = vec![None; tags.len()];
    for (i, r) in items {
        results[i] = Some(r);
    }
    results
        .into_iter()
        .zip(tags)
        .map(|(r, tag)| {
            r.unwrap_or_else(|| {
                failed(
                    tag,
                    TagError::comm(CommKind::Protocol, "no result for the node"),
                )
            })
        })
        .collect()
}

/// The default PKI directory: per user, so no other user can read the client key or plant trusted servers.
fn default_pki_dir() -> PathBuf {
    let env = |name: &str| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let base = if cfg!(windows) {
        env("LOCALAPPDATA")
    } else {
        env("XDG_DATA_HOME").or_else(|| env("HOME").map(|h| h.join(".local").join("share")))
    };
    match base {
        Some(base) => base.join("ciplink").join("opcua-pki"),
        None => {
            let user = env("USERNAME")
                .or_else(|| env("USER"))
                .map(|u| u.to_string_lossy().into_owned())
                .unwrap_or_default();
            std::env::temp_dir().join(format!("ciplink-opcua-pki-{user}"))
        }
    }
}

// ------------------------------------------------------------------------------------------------ the link

/// What the event loop's watcher shares with the protocol state.
struct LinkState {
    /// True while the library's session is connected (also the driver's `connected()`).
    up: Arc<AtomicBool>,
    up_tx: watch::Sender<bool>,
    /// The event loop ended: the library gave up (or reconnecting is off).
    ended: AtomicBool,
    /// Why the link is down.
    cause: Mutex<Option<Error>>,
    /// The server's MaxNodesPerRead and MaxNodesPerWrite (0: no limit).
    max_read: AtomicUsize,
    max_write: AtomicUsize,
    /// Tells the session core about a loss while nothing is queued.
    watch: Option<LinkWatch>,
    /// Held while subscriptions are moved, made again or deleted.
    subs_turn: tokio::sync::Mutex<()>,
}

impl LinkState {
    fn new(up: Arc<AtomicBool>, watch: Option<LinkWatch>) -> Self {
        LinkState {
            up,
            up_tx: watch::Sender::new(false),
            ended: AtomicBool::new(false),
            cause: Mutex::new(None),
            max_read: AtomicUsize::new(0),
            max_write: AtomicUsize::new(0),
            watch,
            subs_turn: tokio::sync::Mutex::new(()),
        }
    }

    fn is_up(&self) -> bool {
        *self.up_tx.borrow()
    }

    fn set_up(&self, up: bool) {
        self.up.store(up, Ordering::SeqCst);
        self.up_tx.send_replace(up);
    }

    fn down(&self, error: Error) {
        self.set_up(false);
        *lock(&self.cause) = Some(error.clone());
        if let Some(watch) = &self.watch {
            watch.lost(error);
        }
    }

    fn max_read(&self) -> usize {
        self.max_read.load(Ordering::SeqCst)
    }

    fn max_write(&self) -> usize {
        self.max_write.load(Ordering::SeqCst)
    }

    fn cause(&self) -> Error {
        lock(&self.cause)
            .clone()
            .unwrap_or_else(|| Error::comm(CommKind::Reconnecting, "OPC UA: reconnecting"))
    }
}

struct Link {
    session: Arc<Session>,
    task: tokio::task::JoinHandle<()>,
    state: Arc<LinkState>,
}

/// A subscription the driver pushes data changes to (OPC UA monitored items).
struct PushSub {
    shared: Arc<SubShared>,
    /// The OPC UA subscription id on the current session.
    id: Mutex<Option<u32>>,
    /// Per tag, the sequence number of the notification message its value last came from.
    applied: Mutex<Vec<u32>>,
    /// Created on the current session (or being created).
    created: AtomicBool,
}

/// Delivers the data changes of `msg`: a tag takes a value only from a message at least as new as the one it
/// last took one from (a republished message is older).
fn apply(sub: &PushSub, msg: &NotificationMessage) {
    let seq = msg.sequence_number;
    let tags = sub.shared.tags();
    let mut items = Vec::new();
    {
        let mut applied = lock(&sub.applied);
        for data in msg.notification_data.iter().flatten() {
            let Some(change) = data.inner_as::<DataChangeNotification>() else {
                continue;
            };
            for n in change.monitored_items.iter().flatten() {
                let Some(i) = (n.client_handle as usize).checked_sub(1) else {
                    continue;
                };
                let (Some(tag), Some(last)) = (tags.get(i), applied.get_mut(i)) else {
                    continue;
                };
                if seq >= *last {
                    *last = seq;
                    items.push((i, result_of(tag, &n.value)));
                }
            }
        }
    }
    sub.shared.deliver_items(items);
}

/// The notification callback of one subscription. A message the server sent on a connection that was then
/// lost never arrives, and the library does not ask for it again: a gap in the sequence numbers (seen in the
/// next data message, or the next keep-alive, which carries the number of the next message) is republished.
struct Notifier {
    sub: Arc<PushSub>,
    session: Weak<Session>,
    /// The sequence number of the last message the server is known to have sent.
    last: u32,
}

impl OnSubscriptionNotificationCore for Notifier {
    fn on_subscription_notification(&mut self, msg: NotificationMessage, _: MonitoredItemMap<'_>) {
        let seq = msg.sequence_number;
        let data = msg
            .notification_data
            .as_ref()
            .is_some_and(|d| !d.is_empty());
        let sent = if data { seq } else { seq.saturating_sub(1) };
        if sent < self.last {
            // a subscription made again on a new session numbers from 1
            lock(&self.sub.applied).fill(0);
            self.last = sent;
        } else if self.last != 0 && seq > self.last + 1 {
            let missing = (self.last + 1).max(seq.saturating_sub(MAX_REPUBLISH))..seq;
            if let (Some(session), Ok(rt)) = (
                self.session.upgrade(),
                tokio::runtime::Handle::try_current(),
            ) {
                let sub = Arc::clone(&self.sub);
                rt.spawn(async move {
                    let Some(id) = *lock(&sub.id) else { return };
                    for n in missing {
                        if let Ok(msg) = session.republish(id, n).await {
                            apply(&sub, &msg);
                        }
                    }
                });
            }
        }
        self.last = self.last.max(sent);
        if data {
            apply(&self.sub, &msg);
        }
    }
}

type Subs = Arc<Mutex<Vec<Arc<PushSub>>>>;

fn live(subs: &Subs) -> Vec<Arc<PushSub>> {
    lock(subs)
        .iter()
        .filter(|s| !s.shared.is_closed())
        .cloned()
        .collect()
}

/// Every tag of every subscription fails with `error` (the link is down).
fn fail_subs(subs: &Subs, error: &Error) {
    for sub in live(subs) {
        sub.shared.deliver(Err(error.clone()));
    }
}

/// After a reconnect (a reactivated session or a new one): moves the subscriptions to the session, makes again
/// the ones the server no longer has (a new id each), restarts publishing (the library's new publish loop waits
/// for a trigger after a reactivation) and reads every subscribed node once, so the subscriptions report good
/// values again (a moved subscription only reports what changes).
async fn refresh(session: Arc<Session>, state: Arc<LinkState>, subs: Subs) {
    let _turn = state.subs_turn.lock().await;
    session.trigger_publish_now();
    // closed ones too (not deleted yet): prune must not delete an id the server has given another one since
    let known: Vec<(Arc<PushSub>, u32)> = lock(&subs)
        .iter()
        .filter_map(|s| lock(&s.id).map(|id| (Arc::clone(s), id)))
        .collect();
    if !known.is_empty() {
        let ids: Vec<u32> = known.iter().map(|(_, id)| *id).collect();
        let moved = session
            .transfer_subscriptions(&ids, true)
            .await
            .unwrap_or_default();
        let gone: Vec<&(Arc<PushSub>, u32)> = known
            .iter()
            .enumerate()
            .filter(|(i, _)| !moved.get(*i).is_some_and(|r| r.status_code.is_good()))
            .map(|(_, k)| k)
            .collect();
        if !gone.is_empty() {
            // forget them (on the server if it has them, and in the library) before any is made again: the
            // server may give a new one the same id
            let ids: Vec<u32> = gone.iter().map(|(_, id)| *id).collect();
            log::info!("ciplink opcua: subscriptions {ids:?} are gone; making them again");
            let _ = session.delete_subscriptions(&ids).await;
            for (sub, _) in gone {
                *lock(&sub.id) = None;
                sub.created.store(false, Ordering::SeqCst);
            }
        }
    }
    for sub in live(&subs) {
        if !sub.created.load(Ordering::SeqCst) {
            // made while the link was down, or gone from the server: create it (the server sends its values)
            if let Err(e) = create_on(Arc::clone(&session), Arc::clone(&sub)).await {
                sub.shared.deliver(Err(e));
            }
            continue;
        }
        let before = lock(&sub.applied).clone();
        let Ok(mut items) = read_values(&session, sub.shared.tags(), state.max_read()).await else {
            continue;
        };
        // a notification that came during the read is newer
        let applied = lock(&sub.applied);
        items.retain(|(i, _)| applied.get(*i) == before.get(*i));
        drop(applied);
        sub.shared.deliver_items(items);
    }
}

/// Creates `sub` on the server: an OPC UA subscription at its interval with a monitored item per tag. Does nothing
/// if it was created on this session already.
async fn create_on(session: Arc<Session>, sub: Arc<PushSub>) -> Result<()> {
    if sub.created.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    let result = create_now(&session, &sub).await;
    if result.is_err() {
        sub.created.store(false, Ordering::SeqCst);
    }
    result
}

async fn create_now(session: &Arc<Session>, sub: &Arc<PushSub>) -> Result<()> {
    let tags = sub.shared.tags().to_vec();
    let (nodes, errors) = resolve_all(session, &tags).await;
    sub.shared.deliver_items(errors);
    lock(&sub.applied).fill(0);
    let callback = Notifier {
        sub: Arc::clone(sub),
        session: Arc::downgrade(session),
        last: 0,
    };
    // a keep-alive message about every second (or every interval, if longer): it also shows messages
    // lost with a connection; the server keeps the subscription for SUB_LIFETIME without a client (or what it
    // allows; at least 3 keep-alives)
    let interval = sub.shared.interval();
    let millis = interval.as_millis().max(1);
    let keep_alive = u32::try_from(1000_u128.div_ceil(millis))
        .unwrap_or(1)
        .clamp(1, 1000);
    let lifetime = u32::try_from(SUB_LIFETIME.as_millis().div_ceil(millis))
        .unwrap_or(u32::MAX)
        .max(keep_alive * 3);
    let id = session
        .create_subscription(interval, lifetime, keep_alive, 0, 0, true, callback)
        .await
        .map_err(|e| comm_error(&e))?;
    *lock(&sub.id) = Some(id);
    if nodes.is_empty() {
        return Ok(());
    }
    let items = nodes
        .iter()
        .map(|(i, node)| MonitoredItemCreateRequest {
            item_to_monitor: read_id(node, AttributeId::Value),
            monitoring_mode: MonitoringMode::Reporting,
            requested_parameters: MonitoringParameters {
                client_handle: *i as u32 + 1,
                sampling_interval: interval.as_secs_f64() * 1000.0,
                filter: ExtensionObject::null(),
                queue_size: 1,
                discard_oldest: true,
            },
        })
        .collect();
    let created = session
        .create_monitored_items(id, TimestampsToReturn::Source, items)
        .await
        .map_err(|e| comm_error(&e))?;
    let refused = nodes
        .iter()
        .zip(created)
        .filter(|(_, c)| c.result.status_code.is_bad())
        .map(|((i, _), c)| (*i, failed(&tags[*i], status_error(c.result.status_code))));
    sub.shared.deliver_items(refused.collect::<Vec<_>>());
    Ok(())
}

/// Drives the library's session event loop and turns its events into the link state.
async fn watch_events(
    events: impl Stream<Item = std::result::Result<SessionPollResult, StatusCode>>,
    session: Arc<Session>,
    state: Arc<LinkState>,
    subs: Subs,
    first: oneshot::Sender<Result<()>>,
) {
    let events = std::pin::pin!(events);
    let mut events = events;
    let mut first = Some(first);
    let lost = |code: StatusCode| {
        let mut e = values::comm_status(code);
        if let Error::Comm { kind, .. } = &mut e
            && *kind == CommKind::Protocol
        {
            *kind = CommKind::Lost;
        }
        e
    };
    while let Some(event) = events.next().await {
        match event {
            Ok(SessionPollResult::Reconnected(mode)) => {
                state.set_up(true);
                match first.take() {
                    Some(tx) => {
                        let _ = tx.send(Ok(()));
                    }
                    None => {
                        log::info!("ciplink opcua: reconnected ({mode:?})");
                        if let Some(watch) = &state.watch {
                            watch.restored(); // the session core follows now, not at its next backoff step
                        }
                        tokio::spawn(refresh(
                            Arc::clone(&session),
                            Arc::clone(&state),
                            Arc::clone(&subs),
                        ));
                    }
                }
            }
            Ok(SessionPollResult::ConnectionLost(code)) => {
                let error = lost(code);
                log::warn!("ciplink opcua: connection lost: {error}");
                state.down(error.clone());
                fail_subs(&subs, &error);
            }
            Ok(SessionPollResult::ReconnectFailed(code)) => {
                let error = values::comm_status(code);
                if let Some(tx) = first.take() {
                    let _ = tx.send(Err(error));
                    return;
                }
                state.down(error);
            }
            Ok(_) => {}
            Err(code) => {
                let error = values::comm_status(code);
                if let Some(tx) = first.take() {
                    let _ = tx.send(Err(error));
                    return;
                }
                state.down(error);
                break;
            }
        }
    }
    let was_up = state.is_up();
    if was_up {
        state.down(Error::comm(CommKind::Lost, "OPC UA: connection closed"));
        fail_subs(&subs, &state.cause());
    }
    state.ended.store(true, Ordering::SeqCst);
}

/// Creating sample keypairs in a shared PKI directory is not safe in parallel.
static CLIENT_LOCK: Mutex<()> = Mutex::new(());

// ------------------------------------------------------------------------------------------------ protocol

/// The driver's runtime. Dropped without waiting for its threads: the last owner of the driver state may be
/// one of them (the link watch).
struct Rt(Option<Runtime>);

impl std::ops::Deref for Rt {
    type Target = Runtime;

    fn deref(&self) -> &Runtime {
        self.0.as_ref().expect("the runtime lives until drop")
    }
}

impl Drop for Rt {
    fn drop(&mut self) {
        if let Some(rt) = self.0.take() {
            rt.shutdown_background();
        }
    }
}

pub(crate) struct OpcUa {
    url: String,
    options: OpcUaOptions,
    /// The library's reconnect backoff (initial, max); None: reconnecting is off.
    reconnect: Option<(Duration, Duration)>,
    rt: Rt,
    link: Option<Link>,
    subs: Subs,
    /// Built-in type of each written node.
    types: HashMap<NodeId, VariantScalarTypeId>,
    traffic: Arc<Traffic>,
    up: Arc<AtomicBool>,
    watch: Option<LinkWatch>,
}

impl OpcUa {
    fn new(url: String, options: OpcUaOptions, session: &SessionOptions) -> Result<Self> {
        // the host and port in the thread name, so the library's log lines say which server they are about
        let endpoint = url.split_once("://").map_or(url.as_str(), |(_, rest)| rest);
        let endpoint = endpoint.split('/').next().unwrap_or_default();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name(format!("ciplink-opcua {endpoint}"))
            .enable_all()
            .build()
            .map_err(|e| {
                Error::comm(
                    CommKind::Internal,
                    format!("Failed to start the OPC UA runtime: {e}"),
                )
            })?;
        Ok(OpcUa {
            url,
            options,
            reconnect: session
                .reconnect
                .then_some((session.reconnect_min, session.reconnect_max)),
            rt: Rt(Some(rt)),
            link: None,
            subs: Arc::default(),
            types: HashMap::new(),
            traffic: Arc::default(),
            up: Arc::default(),
            watch: None,
        })
    }

    /// Runs one request on the runtime: counted in the stats, bounded by the timeout.
    fn run<T>(&self, fut: impl Future<Output = Result<T>>) -> Result<T> {
        self.traffic.request();
        let start = Instant::now();
        let limit = self.options.timeout + Duration::from_secs(1);
        // the timer is made inside the runtime
        match self
            .rt
            .block_on(async { tokio::time::timeout(limit, fut).await })
        {
            Ok(Ok(v)) => {
                self.traffic.reply(start.elapsed());
                Ok(v)
            }
            Ok(Err(e)) => {
                if e.comm_kind() == Some(CommKind::Timeout) {
                    self.traffic.timeout();
                } else {
                    self.traffic.reply(start.elapsed());
                }
                Err(e)
            }
            Err(_) => {
                self.traffic.timeout();
                Err(Error::comm(CommKind::Timeout, "OPC UA: no reply in time"))
            }
        }
    }

    fn session(&self) -> Result<Arc<Session>> {
        self.link
            .as_ref()
            .map(|l| Arc::clone(&l.session))
            .ok_or_else(not_connected)
    }

    /// The server's MaxNodesPerRead and MaxNodesPerWrite (0: no limit).
    fn limits(&self) -> (usize, usize) {
        self.link
            .as_ref()
            .map_or((0, 0), |l| (l.state.max_read(), l.state.max_write()))
    }

    fn identity(&self) -> IdentityToken {
        match &self.options.username {
            Some(user) => IdentityToken::UserName(
                user.clone(),
                Password::new(self.options.password.clone().unwrap_or_default()),
            ),
            None => IdentityToken::Anonymous,
        }
    }

    fn connect(&mut self) -> Result<Link> {
        let o = &self.options;
        if o.certificate_path.is_some() != o.private_key_path.is_some() {
            return Err(Error::request(
                "OPC UA: certificate_path and private_key_path go together",
            ));
        }
        let pki = o.pki_dir.clone().unwrap_or_else(default_pki_dir);
        let (initial, max) = self
            .reconnect
            .unwrap_or((Duration::from_millis(100), Duration::from_secs(10)));
        let mut builder = ClientBuilder::new()
            .application_name("ciplink")
            .application_uri("urn:ciplink:client")
            .product_uri("urn:ciplink")
            .session_name("ciplink")
            .pki_dir(pki)
            .create_sample_keypair(o.certificate_path.is_none())
            .trust_server_certs(o.trust_server_certs)
            .verify_server_certs(!o.trust_server_certs)
            .session_retry_limit(if self.reconnect.is_some() { -1 } else { 0 })
            .session_retry_initial(initial)
            .session_retry_max(max)
            .request_timeout(o.timeout)
            // the driver moves or makes again the subscriptions itself after a reconnect, to know their ids
            .recreate_subscriptions(false)
            .ignore_clock_skew(true);
        if let (Some(cert), Some(key)) = (&o.certificate_path, &o.private_key_path) {
            builder = builder.certificate_path(cert).private_key_path(key);
        }
        let mut client = {
            let _lock = lock(&CLIENT_LOCK);
            builder
                .client()
                .map_err(|errors| Error::request(format!("OPC UA client: {}", errors.join("; "))))?
        };
        let endpoint: EndpointDescription = (
            self.url.as_str(),
            o.security_policy.ua().to_uri(),
            o.security_mode.ua(),
            UserTokenPolicy::anonymous(),
        )
            .into();
        let identity = self.identity();
        let state = Arc::new(LinkState::new(Arc::clone(&self.up), self.watch.clone()));
        let subs = Arc::clone(&self.subs);
        let timeout = o.timeout;
        let reconnect = self.reconnect.is_some();
        let what = format!(
            "{} ({} / {})",
            self.url,
            o.security_policy.as_str(),
            o.security_mode.as_str()
        );
        let link_state = Arc::clone(&state);
        self.run(async move {
            let (session, event_loop) = tokio::time::timeout(
                timeout,
                client.connect_to_matching_endpoint(endpoint, identity),
            )
            .await
            .map_err(|_| Error::comm(CommKind::Timeout, format!("OPC UA: no reply from {what}")))?
            .map_err(|e| {
                let mut error = comm_error(&e);
                if let Error::Comm { message, .. } = &mut error {
                    *message = format!("{message} connecting to {what}");
                }
                error
            })?;
            if !reconnect {
                session.disable_reconnects();
            }
            let (tx, rx) = oneshot::channel();
            let task = tokio::spawn(watch_events(
                event_loop.enter(),
                Arc::clone(&session),
                Arc::clone(&link_state),
                subs,
                tx,
            ));
            match tokio::time::timeout(timeout, rx).await {
                Ok(Ok(Ok(()))) => {
                    // the server's operation limits (0 or none: no limit)
                    let limits = [
                        VariableId::Server_ServerCapabilities_OperationLimits_MaxNodesPerRead,
                        VariableId::Server_ServerCapabilities_OperationLimits_MaxNodesPerWrite,
                    ]
                    .map(|v| read_id(&v.into(), AttributeId::Value));
                    let values = session
                        .read(&limits, TimestampsToReturn::Neither, 0.0)
                        .await
                        .unwrap_or_default();
                    for (dv, max) in values
                        .iter()
                        .zip([&link_state.max_read, &link_state.max_write])
                    {
                        if let Some(Variant::UInt32(n)) = &dv.value {
                            max.store(*n as usize, Ordering::SeqCst);
                        }
                    }
                    Ok(Link {
                        session,
                        task,
                        state: link_state,
                    })
                }
                other => {
                    task.abort();
                    Err(match other {
                        Ok(Ok(Err(e))) => e,
                        _ => Error::comm(
                            CommKind::Timeout,
                            format!("OPC UA: no session with {what} in time"),
                        ),
                    })
                }
            }
        })
    }

    /// Deletes the subscriptions their owners closed.
    fn prune(&mut self) {
        if !lock(&self.subs).iter().any(|s| s.shared.is_closed()) {
            return;
        }
        let Some(link) = &self.link else {
            lock(&self.subs).retain(|s| !s.shared.is_closed());
            return;
        };
        let session = Arc::clone(&link.session);
        let state = Arc::clone(&link.state);
        let subs = Arc::clone(&self.subs);
        self.rt.spawn(async move {
            // not while a reconnect moves or makes again the subscriptions: their ids change
            let _turn = state.subs_turn.lock().await;
            let closed: Vec<Arc<PushSub>> = {
                let mut subs = lock(&subs);
                let (closed, open) = std::mem::take(&mut *subs)
                    .into_iter()
                    .partition(|s| s.shared.is_closed());
                *subs = open;
                closed
            };
            let ids: Vec<u32> = closed.iter().filter_map(|s| *lock(&s.id)).collect();
            if !ids.is_empty() {
                let _ = session.delete_subscriptions(&ids).await;
            }
        });
    }

    /// Creates `sub` on the server (see [`create_on`]).
    fn create(&self, sub: &Arc<PushSub>) -> Result<()> {
        let session = self.session()?;
        self.run(create_on(session, Arc::clone(sub)))
    }

    /// Registers a pushed subscription and creates it on the server if connected (else when the link is up again).
    fn add_subscription(&mut self, sub: Arc<PushSub>) -> Result<()> {
        self.prune();
        lock(&self.subs).push(Arc::clone(&sub));
        if self.connected() {
            self.create(&sub)
        } else {
            sub.shared.deliver(Err(not_connected()));
            Ok(())
        }
    }

    fn read_tags(&mut self, tags: &[&str]) -> Result<Vec<TagResult>> {
        self.prune();
        if tags.is_empty() {
            return Ok(Vec::new());
        }
        let session = self.session()?;
        let max = self.limits().0;
        let tags: Vec<String> = tags.iter().map(|t| (*t).to_string()).collect();
        self.run(async move {
            let items = read_values(&session, &tags, max).await?;
            Ok(in_order(&tags, items))
        })
    }

    fn write_tags(&mut self, items: &[(&str, Value)]) -> Result<Vec<TagResult>> {
        self.prune();
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let session = self.session()?;
        let items: Vec<(String, Value)> = items
            .iter()
            .map(|(t, v)| ((*t).to_string(), v.clone()))
            .collect();
        let known = self.types.clone();
        let (max_read, max_write) = self.limits();
        let timeout = self.options.timeout;
        let (results, learned, stale) = self.run(async move {
            // before run's own limit, so the writes the server confirmed are not lost with the call
            let deadline = tokio::time::Instant::now() + timeout;
            let tags: Vec<String> = items.iter().map(|(t, _)| t.clone()).collect();
            let (nodes, mut results) = resolve_all(&session, &tags).await;
            // the built-in type of each node not written before: its DataType, else its current value's type
            let mut learned = HashMap::new();
            let unknown: Vec<&NodeId> = nodes
                .iter()
                .map(|(_, n)| n)
                .filter(|n| !known.contains_key(*n))
                .collect();
            if !unknown.is_empty() {
                let request: Vec<ReadValueId> = unknown
                    .iter()
                    .flat_map(|n| {
                        [
                            read_id(n, AttributeId::DataType),
                            read_id(n, AttributeId::Value),
                        ]
                    })
                    .collect();
                let values = read_all(&session, &request, max_read).await?;
                for (node, pair) in unknown.iter().zip(values.chunks(2)) {
                    // BaseDataType (Variant), Structure (ExtensionObject) and the like say nothing: the current
                    // value's type does
                    let declared = match pair.first().and_then(|dv| dv.value.as_ref()) {
                        Some(Variant::NodeId(id)) => builtin(id).filter(|t| {
                            !matches!(
                                t,
                                VariantScalarTypeId::Variant
                                    | VariantScalarTypeId::ExtensionObject
                                    | VariantScalarTypeId::DataValue
                                    | VariantScalarTypeId::DiagnosticInfo
                            )
                        }),
                        _ => None,
                    };
                    let current = pair
                        .get(1)
                        .and_then(|dv| dv.value.as_ref())
                        .and_then(Variant::scalar_type_id);
                    if let Some(t) = declared.or(current) {
                        learned.insert((*node).clone(), t);
                    }
                }
            }
            let mut writes = Vec::new();
            let mut written = Vec::new();
            for (i, node) in &nodes {
                let (tag, value) = &items[*i];
                let Some(t) = known
                    .get(node)
                    .or_else(|| learned.get(node))
                    .copied()
                    .or_else(|| values::natural_type(value))
                else {
                    results.push((
                        *i,
                        failed(
                            tag,
                            TagError::new("the node's data type is unknown", ErrorKind::BadRequest),
                        ),
                    ));
                    continue;
                };
                let data_type = match value {
                    Value::Array(a) => format!("{}[{}]", values::type_name(t), a.len()),
                    _ => values::type_name(t).to_string(),
                };
                match encode(value, t) {
                    Ok(variant) => {
                        writes.push(WriteValue {
                            node_id: node.clone(),
                            attribute_id: AttributeId::Value as u32,
                            index_range: Default::default(),
                            value: DataValue::value_only(variant),
                        });
                        written.push((*i, data_type));
                    }
                    Err(e) => results.push((
                        *i,
                        TagResult {
                            data_type: Some(data_type),
                            ..failed(tag, e)
                        },
                    )),
                }
            }
            let mut stale = Vec::new();
            if !writes.is_empty() {
                let outcomes = write_chunks(&session, &writes, max_write, deadline).await?;
                for (((i, data_type), outcome), write) in
                    written.into_iter().zip(outcomes).zip(writes)
                {
                    let (tag, value) = &items[i];
                    let error = match outcome {
                        Ok(status) => (!status.is_good()).then(|| status_error(status)),
                        Err(error) => Some(error),
                    };
                    if error
                        .as_ref()
                        .is_some_and(|e| e.kind == ErrorKind::BadValue)
                    {
                        // the node's type may have changed: look it up again next time
                        stale.push(write.node_id);
                    }
                    results.push((
                        i,
                        TagResult {
                            tag: tag.clone(),
                            value: Some(value.clone()),
                            data_type: Some(data_type),
                            error,
                        },
                    ));
                }
            }
            Ok((in_order(&tags, results), learned, stale))
        })?;
        if self.types.len() + learned.len() > TYPES_CAP {
            self.types.clear();
        }
        self.types.extend(learned);
        for node in stale {
            self.types.remove(&node);
        }
        Ok(results)
    }

    fn browse(&mut self, node: &str) -> Result<Vec<OpcUaNode>> {
        self.prune();
        let session = self.session()?;
        let max_read = self.limits().0;
        let node = node.to_string();
        self.run(async move {
            let id = resolve(&session, &node)
                .await
                .map_err(|e| Error::request_kind(e.message, e.kind))?;
            let description_node = id.clone();
            let description = BrowseDescription {
                node_id: id,
                browse_direction: BrowseDirection::Forward,
                reference_type_id: ReferenceTypeId::HierarchicalReferences.into(),
                include_subtypes: true,
                node_class_mask: 0,
                result_mask: BrowseResultMask::All as u32,
            };
            let mut result = session
                .browse(&[description], 0, None)
                .await
                .map_err(|e| comm_error(&e))?
                .into_iter()
                .next()
                .ok_or_else(|| Error::comm(CommKind::Protocol, "OPC UA: empty browse reply"))?;
            let mut references = Vec::new();
            loop {
                if result.status_code.is_bad() {
                    let e = status_error(result.status_code);
                    return Err(Error::request_kind(
                        format!("browse {node}: {}", e.message),
                        e.kind,
                    ));
                }
                references.extend(result.references.take().unwrap_or_default());
                let point: ByteString = result.continuation_point.clone();
                if point.is_null() || point.is_empty() {
                    break;
                }
                result = session
                    .browse_next(false, &[point])
                    .await
                    .map_err(|e| comm_error(&e))?
                    .into_iter()
                    .next()
                    .ok_or_else(|| Error::comm(CommKind::Protocol, "OPC UA: empty browse reply"))?;
            }
            if references.is_empty() {
                // the server may answer an unknown node with no references: say whether it exists
                let class = session
                    .read(
                        &[read_id(&description_node, AttributeId::NodeClass)],
                        TimestampsToReturn::Neither,
                        0.0,
                    )
                    .await
                    .map_err(|e| comm_error(&e))?;
                if let Some(status) = class
                    .first()
                    .and_then(|dv| dv.status)
                    .filter(|s| s.is_bad())
                {
                    let e = status_error(status);
                    return Err(Error::request_kind(
                        format!("browse {node}: {}", e.message),
                        e.kind,
                    ));
                }
                return Ok(Vec::new());
            }
            let mut nodes: Vec<OpcUaNode> = references
                .iter()
                .map(|r| OpcUaNode {
                    node_id: if r.node_id.namespace_uri.is_null() {
                        r.node_id.node_id.to_string()
                    } else {
                        format!(
                            "nsu={};{}",
                            r.node_id.namespace_uri.as_ref(),
                            r.node_id.node_id.identifier
                        )
                    },
                    browse_name: r.browse_name.name.as_ref().to_string(),
                    display_name: r.display_name.text.as_ref().to_string(),
                    node_class: format!("{:?}", r.node_class),
                    data_type: None,
                })
                .collect();
            // the data type and value rank of the variables, then the names of the non built-in data types
            let variables: Vec<usize> = references
                .iter()
                .enumerate()
                .filter(|(_, r)| r.node_class == NodeClass::Variable && r.node_id.server_index == 0)
                .map(|(i, _)| i)
                .collect();
            if variables.is_empty() {
                return Ok(nodes);
            }
            let request: Vec<ReadValueId> = variables
                .iter()
                .flat_map(|i| {
                    let n = &references[*i].node_id.node_id;
                    [
                        read_id(n, AttributeId::DataType),
                        read_id(n, AttributeId::ValueRank),
                    ]
                })
                .collect();
            let attributes = read_all(&session, &request, max_read).await?;
            let mut types: Vec<(usize, Option<NodeId>, i32)> = Vec::new();
            for (i, pair) in variables.iter().zip(attributes.chunks(2)) {
                let data_type = match pair.first().and_then(|dv| dv.value.as_ref()) {
                    Some(Variant::NodeId(id)) => Some((**id).clone()),
                    _ => None,
                };
                let rank = match pair.get(1).and_then(|dv| dv.value.as_ref()) {
                    Some(Variant::Int32(r)) => *r,
                    _ => -1,
                };
                types.push((*i, data_type, rank));
            }
            let mut names: HashMap<NodeId, String> = HashMap::new();
            let others: Vec<NodeId> = types
                .iter()
                .filter_map(|(_, t, _)| t.clone())
                .filter(|t| builtin(t).is_none())
                .collect();
            if !others.is_empty() {
                let request: Vec<ReadValueId> = others
                    .iter()
                    .map(|t| read_id(t, AttributeId::BrowseName))
                    .collect();
                if let Ok(values) = read_all(&session, &request, max_read).await {
                    for (t, dv) in others.iter().zip(values) {
                        if let Some(Variant::QualifiedName(q)) = &dv.value {
                            names.insert(t.clone(), q.name.as_ref().to_string());
                        }
                    }
                }
            }
            for (i, t, rank) in types {
                let Some(t) = t else { continue };
                let name = match builtin(&t) {
                    Some(b) => values::type_name(b).to_string(),
                    None => names.get(&t).cloned().unwrap_or_else(|| t.to_string()),
                };
                let suffix = match rank {
                    0 | 1 => "[]".to_string(),
                    n if n > 1 => format!("[{}]", ",".repeat(n as usize - 1)),
                    _ => String::new(),
                };
                nodes[i].data_type = Some(format!("{name}{suffix}"));
            }
            Ok(nodes)
        })
    }
}

impl Protocol for OpcUa {
    type Facts = ();

    fn facts(&self, _: Option<&()>) {}

    fn endpoint(&self) -> String {
        self.url.clone()
    }

    fn open(&mut self) -> Result<bool> {
        if let Some(link) = &self.link
            && !link.state.ended.load(Ordering::SeqCst)
        {
            // up, or the library is reconnecting: wait for it
            return if link.state.is_up() {
                Ok(true)
            } else {
                self.reopen()
            };
        }
        self.drop_link();
        let link = self.connect()?;
        self.link = Some(link);
        // a new session: create the subscriptions made before it
        self.prune();
        for sub in live(&self.subs) {
            sub.created.store(false, Ordering::SeqCst);
            *lock(&sub.id) = None;
            if let Err(e) = self.create(&sub) {
                sub.shared.deliver(Err(e));
            }
        }
        Ok(true)
    }

    /// The library reconnects on its own (reactivating the session, else creating a new one and moving the
    /// subscriptions over): wait a moment for it; if it gave up, connect again.
    fn reopen(&mut self) -> Result<bool> {
        let Some(link) = &self.link else {
            return self.open();
        };
        if link.state.ended.load(Ordering::SeqCst) {
            return self.open();
        }
        let mut rx = link.state.up_tx.subscribe();
        let up = self
            .rt
            .block_on(async { tokio::time::timeout(REOPEN_WAIT, rx.wait_for(|up| *up)).await })
            .is_ok_and(|r| r.is_ok());
        if up {
            Ok(true)
        } else {
            Err(link.state.cause())
        }
    }

    fn close(&mut self) -> Result<()> {
        lock(&self.subs).retain(|s| !s.shared.is_closed());
        if let Some(link) = self.link.take() {
            link.state.set_up(false);
            let session = Arc::clone(&link.session);
            let timeout = self.options.timeout;
            let _ = self
                .rt
                .block_on(async { tokio::time::timeout(timeout, session.disconnect()).await });
            link.task.abort();
        }
        self.up.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn drop_link(&mut self) {
        if let Some(link) = self.link.take() {
            link.task.abort();
        }
        self.up.store(false, Ordering::SeqCst);
    }

    fn connected(&self) -> bool {
        self.link.as_ref().is_some_and(|l| l.state.is_up())
    }

    fn read(&mut self, tags: &[&str]) -> Result<Vec<TagResult>> {
        self.read_tags(tags)
    }

    fn write(&mut self, items: &[(&str, Value)]) -> Result<Vec<TagResult>> {
        self.write_tags(items)
    }

    /// A read of the server state (`i=2259`).
    fn keep_alive(&mut self) -> Result<()> {
        self.prune();
        let session = self.session()?;
        self.run(async move {
            session
                .read(
                    &[read_id(
                        &VariableId::Server_ServerStatus_State.into(),
                        AttributeId::Value,
                    )],
                    TimestampsToReturn::Neither,
                    0.0,
                )
                .await
                .map(|_| ())
                .map_err(|e| comm_error(&e))
        })
    }

    fn attach_traffic(&mut self, traffic: Arc<Traffic>) {
        self.traffic = traffic;
    }

    fn attach_link_watch(&mut self, watch: LinkWatch) {
        self.watch = Some(watch);
    }
}

// ------------------------------------------------------------------------------------------------ driver

/// An OPC UA client: reads, writes and subscriptions by NodeId, and browsing for tag discovery.
///
/// Every call runs on the driver's [session](crate::session) thread, in queue order; concurrent reads are
/// merged into one Read request. Subscriptions are OPC UA subscriptions with a monitored item per node: the
/// server reports changes, nothing is polled. The library keeps the secure channel and session alive and, after
/// a lost connection, reconnects by itself, reactivating the session (or creating a new one and moving the
/// subscriptions over); the driver's connection state and events follow it.
pub struct OpcUaDriver {
    session: Core<OpcUa>,
    up: Arc<AtomicBool>,
    url: String,
}

impl OpcUaDriver {
    /// A driver for the endpoint `url` (`opc.tcp://host:port/path`, default port 4840); not connected until
    /// [`open`](Self::open). Reconnects in the background ([`SessionOptions::default`]).
    pub fn new(url: &str, options: OpcUaOptions) -> Result<Self> {
        Self::with_session(url, options, SessionOptions::default())
    }

    /// A driver with explicit session options. `reconnect_min` and `reconnect_max` also set the library's own
    /// reconnect backoff; with `reconnect` off a lost connection stays closed.
    pub fn with_session(url: &str, options: OpcUaOptions, session: SessionOptions) -> Result<Self> {
        let url = url.trim();
        let Some(rest) = url.strip_prefix("opc.tcp://") else {
            return Err(Error::request(format!(
                "Invalid OPC UA endpoint {url:?}: expected opc.tcp://host:port/path"
            )));
        };
        let authority = rest.split('/').next().unwrap_or_default();
        let url = if authority.is_empty() {
            return Err(Error::request(format!(
                "Invalid OPC UA endpoint {url:?}: no host"
            )));
        } else if authority
            .rsplit_once(':')
            .is_some_and(|(_, p)| p.parse::<u16>().is_ok())
        {
            url.to_string()
        } else {
            format!(
                "opc.tcp://{authority}:{DEFAULT_PORT}{}",
                &rest[authority.len()..]
            )
        };
        let state = OpcUa::new(url.clone(), options, &session)?;
        let up = Arc::clone(&state.up);
        Ok(OpcUaDriver {
            session: Core::new(state, session),
            up,
            url,
        })
    }

    fn run<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut OpcUa) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        self.session.call(f).wait()
    }

    /// The endpoint URL (with the default port filled in).
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The children of `node` (`"i=85"`, the Objects folder, to start): every node it references with a
    /// hierarchical reference (Organizes, HasComponent, HasProperty, ...), with the data type of variables.
    pub fn browse(&self, node: &str) -> Result<Vec<OpcUaNode>> {
        let node = node.to_string();
        self.run(move |p| p.browse(&node))
    }
}

/// The shared driver calls ([`Driver`](crate::Driver)). `open` connects: GetEndpoints, the secure channel of the
/// configured policy and mode, CreateSession and ActivateSession with the configured identity, then creates the
/// subscriptions made before; always Ok(true) on success, a refused connection, certificate or identity is a
/// CommError. Reads and writes are one Read / Write request of the Value attribute; a written value is converted to
/// the node's built-in type (read once per node from its DataType, else from its current value), and a value that
/// does not fit is that item's `BadValue`. `stats` counts one request and reply per OPC UA service call the driver
/// makes (not the library's own keep-alive and publish requests); byte counts stay 0.
impl crate::Driver for OpcUaDriver {
    fn session(&self) -> &dyn crate::driver::SessionCore {
        &self.session
    }

    fn connected(&self) -> bool {
        self.up.load(Ordering::SeqCst)
    }

    /// Subscribes to `tags`: an OPC UA subscription with publishing interval `options.interval` and one
    /// monitored item per node (sampling at the same interval), the changes delivered like a polled
    /// subscription's ([`Subscription`]); `deadband` is applied by the driver. Made before
    /// [`open`](crate::Driver::open) (or while reconnecting), it is created on the server at the next connect. A
    /// NodeId the server refuses is that tag's error.
    fn subscribe(&self, tags: &[&str], options: SubscribeOptions) -> Result<Subscription> {
        let (subscription, shared) = self.session.subscribe_pushed(tags, options)?;
        let sub = Arc::new(PushSub {
            applied: Mutex::new(vec![0; tags.len()]),
            shared,
            id: Mutex::new(None),
            created: AtomicBool::new(false),
        });
        self.run(move |p| p.add_subscription(sub))?;
        Ok(subscription)
    }
}

impl fmt::Display for OpcUaDriver {
    /// Never waits for I/O.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "OpcUaDriver({})", self.url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prelude::*;
    use crate::session::ConnectionState;

    #[test]
    fn endpoints_get_the_default_port() {
        let d = OpcUaDriver::new("opc.tcp://192.0.2.1/ua", OpcUaOptions::default()).expect("new");
        assert_eq!(d.url(), "opc.tcp://192.0.2.1:4840/ua");
        let d =
            OpcUaDriver::new("opc.tcp://192.0.2.1:48010", OpcUaOptions::default()).expect("new");
        assert_eq!(d.url(), "opc.tcp://192.0.2.1:48010");
        assert!(OpcUaDriver::new("192.0.2.1:4840", OpcUaOptions::default()).is_err());
        assert!(OpcUaDriver::new("opc.tcp:///x", OpcUaOptions::default()).is_err());
    }

    #[test]
    fn policies_and_modes_parse_by_name() {
        assert_eq!(
            "basic256sha256".parse::<SecurityPolicy>().ok(),
            Some(SecurityPolicy::Basic256Sha256)
        );
        assert_eq!(
            "Aes256_Sha256_RsaPss".parse::<SecurityPolicy>().ok(),
            Some(SecurityPolicy::Aes256Sha256RsaPss)
        );
        assert_eq!(
            "SignAndEncrypt".parse::<SecurityMode>().ok(),
            Some(SecurityMode::SignAndEncrypt)
        );
        assert!("Basic128Rsa15".parse::<SecurityPolicy>().is_err());
    }

    #[test]
    fn options_json_never_shows_the_password() {
        let o = OpcUaOptions::default().with_user(Some("op".into()), Some("secret".into()));
        let text = serde_json::to_string(&o).unwrap_or_default();
        assert!(!text.contains("secret"), "{text}");
        assert!(!format!("{o:?}").contains("secret"));
        let back: OpcUaOptions = serde_json::from_str(
            r#"{"security_policy": "Basic256Sha256", "security_mode": "Sign", "password": "x", "timeout": 2.5}"#,
        )
        .unwrap_or_default();
        assert_eq!(back.security_policy, SecurityPolicy::Basic256Sha256);
        assert_eq!(back.security_mode, SecurityMode::Sign);
        assert_eq!(back.password.as_deref(), Some("x"));
        assert_eq!(back.timeout, Duration::from_millis(2500));
    }

    #[test]
    fn requests_before_open_fail_not_connected() {
        let d = OpcUaDriver::new("opc.tcp://192.0.2.1:4840", OpcUaOptions::default()).expect("new");
        let e = d.read(&["i=2258"]).expect_err("not connected");
        assert_eq!(e.comm_kind(), Some(CommKind::NotConnected));
        assert!(!d.connected());
        assert_eq!(d.connection_state(), ConnectionState::Closed);
    }
}
