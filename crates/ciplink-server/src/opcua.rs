//! The OPC UA server (`[opcua]` in the config): a northbound protocol on the [`TagService`], for SCADA and MES
//! clients. Each PLC is a folder of the Objects folder, its tags are variables (structures are objects whose members
//! are their children) with the node ID `ns=<ns of NAMESPACE_URI>;s=<plc>/<tag>`.
//!
//! Values come from TagService subscriptions, held only while an OPC UA client monitors the tag or read it in the
//! last [`READ_HOLD`]: the workers poll what OPC UA clients use, never the whole tag table. Writes go through the
//! service with the session's token (username = token name, password = its secret), so the tag settings, the
//! write patterns, the audit log and the limits apply as for a WebSocket client.
//!
//! [`TagService`]: crate::tagservice::TagService

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use opcua::crypto::{CertificateStore, SecurityPolicy};
use opcua::server::address_space::{
    AccessLevel, AddressSpace, NodeType, ObjectBuilder, ReferenceDirection, VariableBuilder,
};
use opcua::server::authenticator::{
    AuthManager, Password, UserToken, user_pass_security_policy_id,
};
use opcua::server::diagnostics::NamespaceMetadata;
use opcua::server::node_manager::memory::{
    InMemoryNodeManager, InMemoryNodeManagerBuilder, InMemoryNodeManagerImpl,
};
use opcua::server::node_manager::{
    MonitoredItemRef, ParsedReadValueId, ParsedWriteValue, RequestContext, ServerContext, WriteNode,
};
use opcua::server::{CreateMonitoredItem, MonitoredItemHandle, ServerBuilder, ServerEndpoint};
use opcua::types::{
    Array, AttributeId, DataTypeId, DataValue, DateTime, Error, MessageSecurityMode,
    MonitoringMode, NodeId, NumericRange, ObjectId, ObjectTypeId, QualifiedName, ReferenceTypeId,
    StatusCode, TimestampsToReturn, UAString, UserTokenPolicy, UserTokenType, VariableTypeId,
    Variant, VariantScalarTypeId,
};
use serde_json::{Value as Json, json};
use tokio::net::TcpListener;
use tokio::sync::{Notify, mpsc, oneshot};

use crate::config::{OpcuaConfig, TokenConfig};
use crate::kinds::{PlcState, Quality};
use crate::plc::{Catalog, Kind, Node};
use crate::rules::truthy;
use crate::tagpath::QName;
use crate::tagservice::{ClientId, Msg, Shared, Sink, TagInfo, Update, constant_time_eq};
use crate::values::Entry;
use crate::worker::{Structure, WriteResult};

/// The namespace of the tag nodes.
pub const NAMESPACE_URI: &str = "urn:ciplink-server:tags";
/// The OPC UA application URI of the server (and of its self-signed certificate).
pub const APPLICATION_URI: &str = "urn:ciplink-server";
/// A tag read (not monitored) stays polled this long after its last read, so a client that polls with Read does
/// not subscribe and drop it each time.
pub const READ_HOLD: Duration = Duration::from_secs(10);
/// How long a read of a tag that is not polled yet waits for its first value.
pub const READ_WAIT: Duration = Duration::from_secs(5);
/// How long a PublishRequest without a timeout hint stays queued: "no timeout", as async-opcua treats other requests.
pub const PUBLISH_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);
/// How often the subscriptions are checked for an elapsed publishing interval: a publishing interval is served
/// late by up to this much (plus the timer's jitter).
pub const SUBSCRIPTION_TICK: Duration = Duration::from_millis(10);
/// Most nodes per PLC; tags past it are left out (and logged).
pub const MAX_NODES: usize = 100_000;
/// Deepest structure nesting shown.
const MAX_DEPTH: usize = 32;
/// The token name audited for anonymous sessions: they write nothing.
const ANONYMOUS: &str = "anonymous";
/// The prefix of a logged in session's user token (`token:<name>`): no config token can pass as an anonymous
/// session (async-opcua's `ANONYMOUS`) or the other way round.
const TOKEN_PREFIX: &str = "token:";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ------------------------------------------------------------------------------------------------ types

/// The OPC UA type of a tag value (of an array's elements).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scalar {
    /// BOOL
    Bool,
    /// SINT
    SByte,
    /// USINT, BYTE
    Byte,
    /// INT
    Int16,
    /// UINT, WORD
    UInt16,
    /// DINT
    Int32,
    /// UDINT, DWORD
    UInt32,
    /// LINT
    Int64,
    /// ULINT, LWORD
    UInt64,
    /// REAL
    Float,
    /// LREAL
    Double,
    /// STRING and the string types
    String,
    /// Any other type: BaseDataType, the variant follows the value.
    Any,
}

impl Scalar {
    /// The OPC UA type of a controller type name (as clients see it: `BOOL` for a BOOL array, `STRING` for any
    /// string type).
    pub fn of(type_name: &str) -> Self {
        match type_name {
            "BOOL" => Scalar::Bool,
            "SINT" => Scalar::SByte,
            "USINT" | "BYTE" => Scalar::Byte,
            "INT" => Scalar::Int16,
            "UINT" | "WORD" => Scalar::UInt16,
            "DINT" => Scalar::Int32,
            "UDINT" | "DWORD" => Scalar::UInt32,
            "LINT" => Scalar::Int64,
            "ULINT" | "LWORD" => Scalar::UInt64,
            "REAL" => Scalar::Float,
            "LREAL" => Scalar::Double,
            "STRING" => Scalar::String,
            _ => Scalar::Any,
        }
    }

    fn data_type(self) -> DataTypeId {
        match self {
            Scalar::Bool => DataTypeId::Boolean,
            Scalar::SByte => DataTypeId::SByte,
            Scalar::Byte => DataTypeId::Byte,
            Scalar::Int16 => DataTypeId::Int16,
            Scalar::UInt16 => DataTypeId::UInt16,
            Scalar::Int32 => DataTypeId::Int32,
            Scalar::UInt32 => DataTypeId::UInt32,
            Scalar::Int64 => DataTypeId::Int64,
            Scalar::UInt64 => DataTypeId::UInt64,
            Scalar::Float => DataTypeId::Float,
            Scalar::Double => DataTypeId::Double,
            Scalar::String => DataTypeId::String,
            Scalar::Any => DataTypeId::BaseDataType,
        }
    }

    /// The bits of a bit string type, whose values may come as a list of BOOLs.
    fn bits(self) -> bool {
        matches!(
            self,
            Scalar::Byte | Scalar::UInt16 | Scalar::UInt32 | Scalar::UInt64
        )
    }
}

/// A tag variable: the name it has in the tag service and its OPC UA type.
#[derive(Clone, Debug, PartialEq)]
pub struct TagVar {
    /// `<plc>/<tag>`, as the tag service names it.
    pub name: String,
    /// The value's (an array's elements') type.
    pub scalar: Scalar,
    /// The dims of an array, None for a scalar.
    pub dims: Option<Vec<u32>>,
    /// The bits of a bit string (BYTE, WORD, DWORD, LWORD) whose driver reads and writes it as a list of BOOLs
    /// (Logix; an array as one flat list); 0 for any other tag.
    pub bits: u32,
    /// The PLC index of the first element in each dimension of an array (its declared lower bound, S7comm-plus
    /// `Array[1..3]`: 1; none: 0): OPC UA index i is tag element `lower + i`.
    pub lower: Vec<i64>,
}

/// What a write writes: the tag (or element) and its value, and for one element its place in the array variable's
/// flat (row-major) list of elements.
#[derive(Debug, PartialEq)]
struct Prepared {
    name: String,
    value: Json,
    element: Option<usize>,
}

fn non_finite(s: &str) -> Option<f64> {
    match s {
        "NaN" => Some(f64::NAN),
        "Infinity" => Some(f64::INFINITY),
        "-Infinity" => Some(f64::NEG_INFINITY),
        _ => None,
    }
}

/// A word sent as a list of BOOLs (bit 0 first).
fn word<'a>(bits: impl IntoIterator<Item = &'a Json>) -> Option<u64> {
    bits.into_iter()
        .enumerate()
        .try_fold(0u64, |w, (i, b)| match (b.as_bool()?, i < 64) {
            (true, true) => Some(w | 1 << i),
            (false, _) => Some(w),
            (true, false) => None,
        })
}

/// One value of the server's JSON as a variant of `scalar`; None if it does not fit.
pub fn scalar_variant(value: &Json, scalar: Scalar) -> Option<Variant> {
    let int = || -> Option<i128> {
        match value {
            Json::Bool(b) => Some(i128::from(*b)),
            Json::Number(n) => n
                .as_i64()
                .map(i128::from)
                .or_else(|| n.as_u64().map(i128::from)),
            Json::Array(bits) if scalar.bits() => word(bits).map(i128::from),
            _ => None,
        }
    };
    let float = || -> Option<f64> {
        match value {
            Json::Number(n) => n.as_f64(),
            Json::String(s) => non_finite(s),
            _ => None,
        }
    };
    Some(match scalar {
        Scalar::Bool => Variant::Boolean(match value {
            Json::Bool(b) => *b,
            _ => int()? != 0,
        }),
        Scalar::SByte => Variant::SByte(i8::try_from(int()?).ok()?),
        Scalar::Byte => Variant::Byte(u8::try_from(int()?).ok()?),
        Scalar::Int16 => Variant::Int16(i16::try_from(int()?).ok()?),
        Scalar::UInt16 => Variant::UInt16(u16::try_from(int()?).ok()?),
        Scalar::Int32 => Variant::Int32(i32::try_from(int()?).ok()?),
        Scalar::UInt32 => Variant::UInt32(u32::try_from(int()?).ok()?),
        Scalar::Int64 => Variant::Int64(i64::try_from(int()?).ok()?),
        Scalar::UInt64 => Variant::UInt64(u64::try_from(int()?).ok()?),
        Scalar::Float => Variant::Float(float()? as f32),
        Scalar::Double => Variant::Double(float()?),
        Scalar::String => Variant::String(UAString::from(value.as_str()?)),
        Scalar::Any => match value {
            Json::Bool(b) => Variant::Boolean(*b),
            Json::Number(n) => match (n.as_i64(), n.as_u64()) {
                (Some(i), _) => Variant::Int64(i),
                (None, Some(u)) => Variant::UInt64(u),
                _ => Variant::Double(n.as_f64()?),
            },
            Json::String(s) => Variant::String(UAString::from(s.as_str())),
            Json::Null => return None,
            other => Variant::String(UAString::from(other.to_string())),
        },
    })
}

fn flatten<'a>(value: &'a Json, out: &mut Vec<&'a Json>) {
    match value {
        Json::Array(items) => items.iter().for_each(|i| flatten(i, out)),
        other => out.push(other),
    }
}

/// A value of the server's JSON as the variant of a tag variable; None if it does not fit.
pub fn variant(value: &Json, var: &TagVar) -> Option<Variant> {
    let Some(dims) = &var.dims else {
        return scalar_variant(value, var.scalar);
    };
    let Json::Array(_) = value else {
        return None;
    };
    let mut items = Vec::new();
    flatten(value, &mut items);
    let values: Vec<Variant> = if var.bits > 0 {
        // a bit string array comes as one flat list of BOOLs: each word's bits one after another
        let n = var.bits as usize;
        if !items.len().is_multiple_of(n) {
            return None;
        }
        items
            .chunks(n)
            .map(|bits| scalar_variant(&json!(word(bits.iter().copied())?), var.scalar))
            .collect::<Option<_>>()?
    } else {
        items
            .into_iter()
            .map(|v| scalar_variant(v, var.scalar))
            .collect::<Option<_>>()?
    };
    let type_id = match var.scalar {
        Scalar::Any => values
            .first()
            .and_then(|v| v.scalar_type_id())
            .unwrap_or(VariantScalarTypeId::String),
        scalar => scalar_type(scalar),
    };
    let count: u64 = dims.iter().map(|d| u64::from(*d)).product();
    let array = if dims.len() > 1 && values.len() as u64 == count {
        Array::new_multi(type_id, values, dims.clone())
    } else {
        Array::new(type_id, values)
    };
    array.ok().map(|a| Variant::Array(Box::new(a)))
}

fn scalar_type(scalar: Scalar) -> VariantScalarTypeId {
    match scalar {
        Scalar::Bool => VariantScalarTypeId::Boolean,
        Scalar::SByte => VariantScalarTypeId::SByte,
        Scalar::Byte => VariantScalarTypeId::Byte,
        Scalar::Int16 => VariantScalarTypeId::Int16,
        Scalar::UInt16 => VariantScalarTypeId::UInt16,
        Scalar::Int32 => VariantScalarTypeId::Int32,
        Scalar::UInt32 => VariantScalarTypeId::UInt32,
        Scalar::Int64 => VariantScalarTypeId::Int64,
        Scalar::UInt64 => VariantScalarTypeId::UInt64,
        Scalar::Float => VariantScalarTypeId::Float,
        Scalar::Double => VariantScalarTypeId::Double,
        Scalar::String | Scalar::Any => VariantScalarTypeId::String,
    }
}

/// A written variant as the server's JSON; None for a type the tags do not have (or a non-finite float).
pub fn json_of(value: &Variant) -> Option<Json> {
    let finite = |v: f64| v.is_finite().then(|| json!(v));
    Some(match value {
        Variant::Boolean(b) => json!(b),
        Variant::SByte(v) => json!(v),
        Variant::Byte(v) => json!(v),
        Variant::Int16(v) => json!(v),
        Variant::UInt16(v) => json!(v),
        Variant::Int32(v) => json!(v),
        Variant::UInt32(v) => json!(v),
        Variant::Int64(v) => json!(v),
        Variant::UInt64(v) => json!(v),
        Variant::Float(v) => finite(f64::from(*v))?,
        Variant::Double(v) => finite(*v)?,
        Variant::String(s) => json!(s.as_ref()),
        Variant::Array(a) => Json::Array(a.values.iter().map(json_of).collect::<Option<_>>()?),
        _ => return None,
    })
}

/// A written bit string (an unsigned integer, or an array of them) as the flat list of BOOLs its driver takes,
/// bit 0 first; None if a word does not fit in `bits`.
fn bit_list(value: &Json, bits: u32) -> Option<Json> {
    let mut words = Vec::new();
    flatten(value, &mut words);
    let mut out = Vec::with_capacity(words.len() * bits as usize);
    for w in words {
        let w = w.as_u64().filter(|w| bits >= 64 || w >> bits == 0)?;
        out.extend((0..bits).map(|i| Json::Bool((w >> i) & 1 == 1)));
    }
    Some(Json::Array(out))
}

/// The status of a cache entry: good is Good, stale (connection lost, last value kept) is Uncertain, the rest Bad.
pub fn status_of(entry: &Entry) -> StatusCode {
    let kind = entry.error.as_ref().map(|e| e.kind);
    match entry.quality {
        Quality::Good => StatusCode::Good,
        Quality::Stale if !entry.value.is_null() => StatusCode::UncertainLastUsableValue,
        Quality::Stale => StatusCode::BadNotConnected,
        Quality::Missing if kind == Some(ciplink::ErrorKind::Access) => StatusCode::BadNotReadable,
        Quality::Missing => StatusCode::BadNotFound,
        Quality::Bad => match kind {
            Some(ciplink::ErrorKind::Comm | ciplink::ErrorKind::Refused) => {
                StatusCode::BadCommunicationError
            }
            _ => StatusCode::BadDeviceFailure,
        },
    }
}

/// The status of a write's result.
pub fn write_status(result: &WriteResult) -> StatusCode {
    use crate::kinds::WriteErrorKind as K;
    use ciplink::ErrorKind as E;
    if result.ok {
        return StatusCode::Good;
    }
    match result.kind {
        Some(K::NotAllowed) => StatusCode::BadUserAccessDenied,
        Some(K::NotWritable | K::Core(E::Access)) => StatusCode::BadNotWritable,
        Some(K::OutOfRange) => StatusCode::BadOutOfRange,
        Some(K::Busy) => StatusCode::BadTooManyOperations,
        Some(K::Core(E::BadValue)) => StatusCode::BadTypeMismatch,
        Some(K::Core(E::BadRequest)) => StatusCode::BadWriteNotSupported,
        Some(K::Core(E::NotFound)) => StatusCode::BadNotFound,
        Some(K::Core(E::Refused | E::TableChanged)) => StatusCode::BadNotConnected,
        Some(K::Core(E::Comm)) => StatusCode::BadCommunicationError,
        Some(K::Core(E::Device)) => StatusCode::BadDeviceFailure,
        _ => StatusCode::BadUnexpectedError,
    }
}

/// Milliseconds since the epoch as an OPC UA time.
fn time(ms: i64) -> DateTime {
    // 100 ns ticks since 1601-01-01
    DateTime::from((ms + 11_644_473_600_000).saturating_mul(10_000))
}

/// A cache entry as the data value of a tag variable; a value that does not fit the variable's type is
/// `BadTypeMismatch`.
pub fn data_value(entry: &Entry, var: &TagVar) -> DataValue {
    let value = variant(&entry.value, var);
    let status = if value.is_none() && !entry.value.is_null() {
        StatusCode::BadTypeMismatch
    } else {
        status_of(entry)
    };
    DataValue {
        value,
        status: Some(status),
        source_timestamp: Some(time(entry.t)),
        server_timestamp: Some(DateTime::now()),
        ..Default::default()
    }
}

fn no_value(status: StatusCode) -> DataValue {
    DataValue {
        value: None,
        status: Some(status),
        server_timestamp: Some(DateTime::now()),
        ..Default::default()
    }
}

// ------------------------------------------------------------------------------------------------ demand

/// Which tags the OPC UA clients use, and what the service was last told.
#[derive(Default)]
struct Demand {
    /// monitored item -> its tag, and whether it samples (its monitoring mode is not Disabled)
    monitored: HashMap<MonitoredItemHandle, (String, bool)>,
    /// every monitored item of the tag nodes (tags, structures, folders), for the limit per subscription
    items: HashSet<MonitoredItemHandle>,
    /// tag -> sampling monitored items of it
    counts: HashMap<String, usize>,
    /// tag -> until when a read keeps it polled
    leases: HashMap<String, Instant>,
    /// what is subscribed, in chunks of at most `max_tags_per_sub` (one subscription key each)
    chunks: Vec<Vec<String>>,
    subscribed: BTreeSet<String>,
    /// subscribed tags that have had a value since they were subscribed
    have: HashSet<String>,
}

impl Demand {
    /// A monitored item starts or stops sampling its tag.
    fn count(&mut self, name: &str, sampling: bool) {
        if sampling {
            *self.counts.entry(name.to_owned()).or_default() += 1;
        } else if let Some(n) = self.counts.get_mut(name) {
            *n -= 1;
            if *n == 0 {
                self.counts.remove(name);
            }
        }
    }
}

/// What the node manager, the authenticator and the sink share.
pub(crate) struct State {
    shared: Arc<Shared>,
    tx: mpsc::UnboundedSender<Msg>,
    next_id: Arc<AtomicU64>,
    /// the index of NAMESPACE_URI, set when the node manager is built
    ns: AtomicU16,
    /// the client that holds the subscriptions
    reader: ClientId,
    sink: Arc<OpcSink>,
    /// tag variables by node ID
    vars: RwLock<HashMap<NodeId, TagVar>>,
    demand: Mutex<Demand>,
    arrived: Notify,
    /// token name (None for anonymous sessions) -> the client that writes with it
    writers: Mutex<HashMap<Option<String>, ClientId>>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<WriteResult>>>>,
    next_write: AtomicU64,
    /// a polling subscribe failed: the next sync sends every chunk again
    resync: Arc<AtomicBool>,
}

impl State {
    /// How many tags the polling client can hold: `max_subs_per_session` subscriptions of `max_tags_per_sub`.
    fn capacity(&self) -> usize {
        let c = &self.shared.config;
        c.max_subs_per_session.saturating_mul(c.max_tags_per_sub)
    }

    fn ns(&self) -> u16 {
        self.ns.load(Ordering::Relaxed)
    }

    fn var(&self, id: &NodeId) -> Option<TagVar> {
        self.vars
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .cloned()
    }

    fn connected(&self, name: &str) -> bool {
        QName::split(name)
            .and_then(|(plc, _)| self.shared.workers.get(plc))
            .is_some_and(|w| w.state() == PlcState::Connected)
    }

    /// Tells the service what to poll, if that changed (or a subscribe failed): the monitored tags and the ones
    /// read lately, as many as the polling client can hold, monitored ones first.
    fn sync(&self, demand: &mut Demand) {
        let now = Instant::now();
        demand.leases.retain(|_, until| *until > now);
        let capacity = self.capacity();
        let mut wanted: BTreeSet<String> = demand.counts.keys().take(capacity).cloned().collect();
        for name in demand.leases.keys() {
            if wanted.len() >= capacity {
                break;
            }
            wanted.insert(name.clone());
        }
        let resync = self.resync.swap(false, Ordering::Relaxed);
        if wanted == demand.subscribed && !resync {
            return;
        }
        if resync {
            demand.chunks.clear();
        }
        demand.have.retain(|n| wanted.contains(n));
        let max = self.shared.config.max_tags_per_sub;
        let list: Vec<String> = wanted.iter().cloned().collect();
        let chunks: Vec<Vec<String>> = list.chunks(max).map(<[String]>::to_vec).collect();
        let reader = self.reader;
        for (i, chunk) in chunks.iter().enumerate() {
            if demand.chunks.get(i) == Some(chunk) {
                continue;
            }
            let chunk = chunk.clone();
            let resync = Arc::clone(&self.resync);
            let _ = self.tx.send(Msg::Call(Box::new(move |service| {
                if let Err(err) = service.subscribe(reader, &i.to_string(), Some(&chunk), 1, None) {
                    log::warn!("OPC UA: cannot subscribe: {err}");
                    resync.store(true, Ordering::Relaxed);
                }
            })));
        }
        for i in chunks.len()..demand.chunks.len() {
            let _ = self.tx.send(Msg::Call(Box::new(move |service| {
                service.unsubscribe(reader, &i.to_string());
            })));
        }
        demand.chunks = chunks;
        demand.subscribed = wanted;
    }

    /// Makes sure these tags are polled (with `lease`, for [`READ_HOLD`] from now) and waits up to [`READ_WAIT`]
    /// for their values; returns the status of each that has none. A tag the polling has no room for is
    /// `BadResourceUnavailable` at once: waiting would not bring its value.
    async fn want(&self, names: &[&str], lease: bool) -> HashMap<String, StatusCode> {
        if names.is_empty() {
            return HashMap::new();
        }
        let (names, mut full) = {
            let mut demand = lock(&self.demand);
            if lease {
                let until = Instant::now() + READ_HOLD;
                for name in names {
                    demand.leases.insert((*name).to_owned(), until);
                }
            }
            self.sync(&mut demand);
            let (polled, full): (Vec<&str>, Vec<&str>) =
                names.iter().partition(|n| demand.subscribed.contains(**n));
            let full: HashMap<String, StatusCode> = full
                .into_iter()
                .map(|n| (n.to_owned(), StatusCode::BadResourceUnavailable))
                .collect();
            (polled, full)
        };
        if names.is_empty() {
            return full;
        }
        let deadline = tokio::time::Instant::now() + READ_WAIT;
        loop {
            let arrived = self.arrived.notified();
            tokio::pin!(arrived);
            arrived.as_mut().enable();
            let (waiting, missing) = {
                let demand = lock(&self.demand);
                let missing: Vec<&str> = names
                    .iter()
                    .copied()
                    .filter(|n| !demand.have.contains(*n))
                    .collect();
                (missing.iter().any(|n| self.connected(n)), missing)
            };
            if !waiting || tokio::time::timeout_at(deadline, arrived).await.is_err() {
                full.extend(missing.into_iter().map(|n| {
                    let status = if self.connected(n) {
                        StatusCode::BadWaitingForInitialData
                    } else {
                        StatusCode::BadNotConnected
                    };
                    (n.to_owned(), status)
                }));
                return full;
            }
        }
    }

    /// The config token a session logged in with; None for an anonymous session.
    fn token(&self, user: &UserToken) -> Option<&TokenConfig> {
        let name = user.0.strip_prefix(TOKEN_PREFIX)?;
        self.shared.config.tokens.get(name)
    }

    /// The token's client (an anonymous session's has no write patterns), opened on its first write.
    fn writer(&self, token: Option<&TokenConfig>) -> ClientId {
        let key = token.map(|t| t.name.clone());
        let mut writers = lock(&self.writers);
        if let Some(id) = writers.get(&key) {
            return *id;
        }
        let config = token.cloned().unwrap_or_else(|| TokenConfig {
            name: ANONYMOUS.into(),
            ..Default::default()
        });
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let sink: Arc<dyn Sink> = Arc::clone(&self.sink) as Arc<dyn Sink>;
        let _ = self.tx.send(Msg::Open(id, config, sink));
        writers.insert(key, id);
        id
    }

    /// Queues a write with the service; the receiver gets its result.
    fn submit(
        &self,
        client: ClientId,
        name: String,
        value: Json,
    ) -> oneshot::Receiver<WriteResult> {
        let n = self.next_write.fetch_add(1, Ordering::Relaxed);
        let (done, result) = oneshot::channel();
        lock(&self.pending).insert(n, done);
        let sent = self.tx.send(Msg::Call(Box::new(move |service| {
            service.write(client, Some(json!(n)), &name, &value, None);
        })));
        if sent.is_err() {
            lock(&self.pending).remove(&n); // the receiver sees the server stopping
        }
        result
    }

    /// What a write writes, or why it is refused before it reaches the service.
    fn prepare(&self, write: &ParsedWriteValue) -> Result<Prepared, StatusCode> {
        if write.attribute_id != AttributeId::Value {
            return Err(StatusCode::BadNotWritable);
        }
        let var = self.var(&write.node_id).ok_or(StatusCode::BadNotWritable)?;
        prepare(&var, &write.index_range, write.value.value.as_ref())
    }

    /// The session's token may write the tag: the tag settings make it writable and a write pattern matches.
    fn may_write(&self, user: &UserToken, name: &str) -> bool {
        match (self.token(user), QName::split(name)) {
            (Some(token), Some((plc, tag))) => self.shared.writable_by(token, plc, tag, &[name]),
            _ => false,
        }
    }

    /// After a good write, puts the value read back into the variable (an element into its array) before the
    /// write's response goes out, so a Read straight after it sees the new value; the next poll confirms it.
    async fn written(&self, var: String, element: Option<usize>, value: Json) {
        if value.is_null() {
            return;
        }
        let (done, applied) = oneshot::channel();
        let event = Event::Written {
            var,
            element,
            value,
            done,
        };
        if self.sink.events.send(event).is_ok() {
            let _ = tokio::time::timeout(Duration::from_secs(1), applied).await;
        }
    }
}

/// The tag and value of a write of `var` with this index range: the whole variable, or one element of an array
/// by the PLC's own index (OPC UA counts from 0 in each dimension, the PLC from the declared lower bound).
fn prepare(
    var: &TagVar,
    range: &NumericRange,
    value: Option<&Variant>,
) -> Result<Prepared, StatusCode> {
    let mut value = value.ok_or(StatusCode::BadTypeMismatch)?;
    let (name, element) = match (range, &var.dims) {
        (NumericRange::None, _) => (var.name.clone(), None),
        (NumericRange::Index(_) | NumericRange::MultipleRanges(_), Some(dims)) => {
            let indexes: Vec<u32> = match range {
                NumericRange::Index(i) => vec![*i],
                NumericRange::MultipleRanges(ranges) => ranges
                    .iter()
                    .map(|r| match r {
                        NumericRange::Index(i) => Some(*i),
                        _ => None,
                    })
                    .collect::<Option<_>>()
                    .ok_or(StatusCode::BadWriteNotSupported)?, // a range of elements
                _ => Vec::new(),
            };
            if indexes.len() != dims.len() {
                return Err(StatusCode::BadIndexRangeInvalid);
            }
            if indexes.iter().zip(dims).any(|(i, d)| i >= d) {
                return Err(StatusCode::BadIndexRangeNoData);
            }
            if let Variant::Array(a) = value {
                match a.values.as_slice() {
                    [one] => value = one,
                    _ => return Err(StatusCode::BadIndexRangeInvalid),
                }
            }
            let plc: Vec<String> = indexes
                .iter()
                .enumerate()
                .map(|(n, i)| (var.lower.get(n).copied().unwrap_or(0) + i64::from(*i)).to_string())
                .collect();
            let flat = indexes
                .iter()
                .zip(dims)
                .fold(0usize, |flat, (i, d)| flat * *d as usize + *i as usize);
            (format!("{}[{}]", var.name, plc.join(",")), Some(flat))
        }
        _ => return Err(StatusCode::BadWriteNotSupported),
    };
    let mut json = json_of(value).ok_or(StatusCode::BadTypeMismatch)?;
    if var.bits > 0 {
        json = bit_list(&json, var.bits).ok_or(StatusCode::BadTypeMismatch)?;
    }
    Ok(Prepared {
        name,
        value: json,
        element,
    })
}

/// The entry of a variable after a good write: `value` read back, or for one element the latest entry of the array
/// with that element replaced (None when the array has no good value to patch).
fn written_entry(
    latest: Option<&Entry>,
    var: &TagVar,
    element: Option<usize>,
    value: Json,
) -> Option<Entry> {
    let value = match element {
        None => value,
        Some(i) => {
            let entry = latest.filter(|e| e.quality == Quality::Good)?;
            let mut items = Vec::new();
            flatten(&entry.value, &mut items);
            let mut items: Vec<Json> = items.into_iter().cloned().collect();
            // a Logix bit string array is one flat list of BOOLs: the element is `bits` of them
            let (start, new) = match (var.bits as usize, value) {
                (0, v) => (i, vec![v]),
                (n, Json::Array(bits)) if bits.len() == n => (i * n, bits),
                _ => return None,
            };
            let place = items.get_mut(start..start + new.len())?;
            place.clone_from_slice(&new);
            Json::Array(items)
        }
    };
    Some(Entry {
        value,
        quality: Quality::Good,
        t: crate::values::now_ms(),
        error: None,
    })
}

// ------------------------------------------------------------------------------------------------ sink

/// What the OPC UA side gets from the service.
enum Event {
    Values(Vec<(String, Entry)>),
    /// A good write of a variable (`element`: one element of its flat list) read back `value`; `done` once applied.
    Written {
        var: String,
        element: Option<usize>,
        value: Json,
        done: oneshot::Sender<()>,
    },
    /// A PLC connected or reloaded: rebuild the folders whose tag tables changed.
    Rebuild,
}

/// The sink of the OPC UA clients (the reader and the writers): values go to the apply task, write results to
/// the waiting writes.
pub(crate) struct OpcSink {
    events: mpsc::UnboundedSender<Event>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<WriteResult>>>>,
}

impl Sink for OpcSink {
    fn values(&self, updates: Vec<(String, Arc<Update>)>) {
        let entries = updates
            .into_iter()
            .map(|(name, update)| (name, update.entry.clone()))
            .collect();
        let _ = self.events.send(Event::Values(entries));
    }

    fn info(&self, _info: Vec<(String, TagInfo)>) {}

    fn status(&self, _states: &[(String, PlcState)]) {
        let _ = self.events.send(Event::Rebuild);
    }

    fn meta(&self, _plc: &str) {
        let _ = self.events.send(Event::Rebuild);
    }

    fn write_done(&self, reply_to: Json, result: &WriteResult) {
        let done = reply_to
            .as_u64()
            .and_then(|n| lock(&self.pending).remove(&n));
        if let Some(done) = done {
            let _ = done.send(result.clone());
        }
    }
}

// ------------------------------------------------------------------------------------------------ address space

/// Builds the nodes of one PLC's tag table under its folder.
struct Build<'a> {
    ns: u16,
    plc: &'a str,
    catalog: &'a Catalog,
    shared: &'a Shared,
    space: &'a mut AddressSpace,
    /// the nodes made, folder excluded
    ids: Vec<NodeId>,
    vars: HashMap<NodeId, TagVar>,
}

impl Build<'_> {
    fn id(&self, path: &str) -> NodeId {
        NodeId::new(self.ns, format!("{}/{path}", self.plc))
    }

    fn full(&self) -> bool {
        self.ids.len() >= MAX_NODES
    }

    /// The tag table: each tag under the PLC folder, program tags in a folder per program.
    fn tags(&mut self) {
        let folder = NodeId::new(self.ns, self.plc.to_owned());
        let mut programs: HashSet<String> = HashSet::new();
        let catalog = self.catalog;
        for (name, node) in &catalog.tags {
            if self.full() {
                log::warn!(
                    "OPC UA: PLC {} has more than {MAX_NODES} nodes; the rest are left out",
                    self.plc
                );
                return;
            }
            let (parent, browse) = match name.split_once('.') {
                Some((program, rest)) if program.to_ascii_lowercase().starts_with("program:") => {
                    let id = self.id(program);
                    if programs.insert(program.to_owned()) {
                        ObjectBuilder::new(&id, QualifiedName::new(self.ns, program), program)
                            .is_folder()
                            .organized_by(folder.clone())
                            .insert(self.space);
                        self.ids.push(id.clone());
                    }
                    (id, rest)
                }
                _ => (folder.clone(), name.as_str()),
            };
            self.node(name, browse, node, &parent, ReferenceTypeId::Organizes, 0);
        }
    }

    /// A tag, member or element: a variable, or an object with its members (elements) as components.
    fn node(
        &mut self,
        path: &str,
        browse: &str,
        node: &Node,
        parent: &NodeId,
        reference: ReferenceTypeId,
        depth: usize,
    ) {
        if self.full() || depth > MAX_DEPTH {
            return;
        }
        let id = self.id(path);
        let qname = QualifiedName::new(self.ns, browse);
        if node.kind != Kind::Struct {
            self.variable(&id, qname, browse, path, node, parent, reference);
            return;
        }
        ObjectBuilder::new(&id, qname, browse)
            .has_type_definition(ObjectTypeId::BaseObjectType)
            .reference(parent.clone(), reference, ReferenceDirection::Inverse)
            .insert(self.space);
        self.ids.push(id.clone());
        if !node.dims.is_empty() {
            // an array of structures: one object per element
            let element = Node {
                dims: Vec::new(),
                ..node.clone()
            };
            for index in indexes(&node.dims, &node.lower) {
                let name = format!("[{index}]");
                self.node(
                    &format!("{path}{name}"),
                    &name,
                    &element,
                    &id,
                    ReferenceTypeId::HasComponent,
                    depth + 1,
                );
                if self.full() {
                    return;
                }
            }
            return;
        }
        let Some(t) = self.catalog.type_def(&node.type_name) else {
            return;
        };
        let members = t.aoi.as_ref().map_or(&t.public, |a| &a.readable);
        for member in members {
            if let Some(m) = t.members.get(member) {
                self.node(
                    &format!("{path}.{member}"),
                    member,
                    m,
                    &id,
                    ReferenceTypeId::HasComponent,
                    depth + 1,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn variable(
        &mut self,
        id: &NodeId,
        qname: QualifiedName,
        browse: &str,
        path: &str,
        node: &Node,
        parent: &NodeId,
        reference: ReferenceTypeId,
    ) {
        let scalar = Scalar::of(node.client_type());
        // Logix reads a WORD as a list of BOOLs; S7 and S7comm-plus as an integer (Modbus has no bit strings)
        let bools = self
            .shared
            .config
            .plcs
            .get(self.plc)
            .is_some_and(|p| p.protocol == "logix");
        let bits = match node.client_type() {
            "BYTE" if bools => 8,
            "WORD" if bools => 16,
            "DWORD" if bools => 32,
            "LWORD" if bools => 64,
            _ => 0,
        };
        let dims: Option<Vec<u32>> = (!node.dims.is_empty()).then(|| {
            node.client_dims()
                .iter()
                .map(|d| u32::try_from(*d).unwrap_or(u32::MAX))
                .collect()
        });
        let mut access = AccessLevel::CURRENT_READ;
        if truthy(self.shared.rules.effective(self.plc, path).get("writable")) {
            access |= AccessLevel::CURRENT_WRITE;
        }
        let mut builder = VariableBuilder::new(id, qname, browse)
            .data_type(scalar.data_type())
            .access_level(access)
            .user_access_level(access)
            .has_type_definition(VariableTypeId::BaseDataVariableType)
            .reference(parent.clone(), reference, ReferenceDirection::Inverse);
        builder = match &dims {
            None => builder.value_rank(-1),
            Some(dims) => builder
                .value_rank(i32::try_from(dims.len()).unwrap_or(1))
                .array_dimensions(dims),
        };
        builder.insert(self.space);
        if let Some(NodeType::Variable(v)) = self.space.find_mut(id) {
            v.set_data_value(no_value(StatusCode::BadWaitingForInitialData));
        }
        self.ids.push(id.clone());
        self.vars.insert(
            id.clone(),
            TagVar {
                name: format!("{}/{path}", self.plc),
                scalar,
                dims,
                bits,
                lower: node.lower.clone(),
            },
        );
    }
}

/// The indexes of an array of these dims and lower bounds (none: 0), as a tag path writes them (`3`, `1,2`).
fn indexes(dims: &[u64], lower: &[i64]) -> Vec<String> {
    let mut out = vec![String::new()];
    for (n, d) in dims.iter().enumerate() {
        let low = lower.get(n).copied().unwrap_or(0);
        let mut next = Vec::new();
        for prefix in &out {
            for i in (0..*d).map(|i| low + i as i64) {
                next.push(if n == 0 {
                    i.to_string()
                } else {
                    format!("{prefix},{i}")
                });
                if next.len() >= MAX_NODES {
                    return next;
                }
            }
        }
        out = next;
    }
    out
}

// ------------------------------------------------------------------------------------------------ node manager

/// The node manager of the tag nodes.
pub(crate) struct TagNodes {
    state: Arc<State>,
}

type Manager = InMemoryNodeManager<TagNodes>;

#[async_trait]
impl InMemoryNodeManagerImpl for TagNodes {
    async fn init(&self, space: &mut AddressSpace, _context: ServerContext) {
        let objects: NodeId = ObjectId::ObjectsFolder.into();
        for plc in self.state.shared.workers.keys() {
            let id = NodeId::new(self.state.ns(), plc.clone());
            space.add_folder(
                &id,
                QualifiedName::new(self.state.ns(), plc.as_str()),
                plc.as_str(),
                &objects,
            );
        }
    }

    fn name(&self) -> &str {
        "ciplink"
    }

    fn namespaces(&self) -> Vec<NamespaceMetadata> {
        vec![NamespaceMetadata {
            namespace_uri: NAMESPACE_URI.into(),
            namespace_index: self.state.ns(),
            ..Default::default()
        }]
    }

    async fn read_values(
        &self,
        context: &RequestContext,
        address_space: &opcua::sync::RwLock<AddressSpace>,
        nodes: &[&ParsedReadValueId],
        max_age: f64,
        timestamps_to_return: TimestampsToReturn,
    ) -> Vec<DataValue> {
        let names: Vec<Option<String>> = nodes
            .iter()
            .map(|n| self.state.var(&n.node_id).map(|v| v.name))
            .collect();
        let wanted: Vec<&str> = names.iter().flatten().map(String::as_str).collect();
        let missing = self.state.want(&wanted, true).await;
        let space = address_space.read();
        nodes
            .iter()
            .zip(&names)
            .map(
                |(node, name)| match name.as_ref().and_then(|n| missing.get(n)) {
                    Some(status) => no_value(*status),
                    None => space.read(context, node, max_age, timestamps_to_return),
                },
            )
            .collect()
    }

    async fn create_value_monitored_items(
        &self,
        context: &RequestContext,
        address_space: &opcua::sync::RwLock<AddressSpace>,
        items: &mut [&mut &mut CreateMonitoredItem],
    ) {
        let names: Vec<Option<String>> = items
            .iter()
            .map(|i| self.state.var(&i.item_to_monitor().node_id).map(|v| v.name))
            .collect();
        let mut wanted: Vec<&str> = Vec::new();
        // items of a new tag past what the polling client can hold: refused, so a client never waits for nothing;
        // and items past max_tags_per_sub in their subscription, each with its own status (async-opcua's own
        // limit would fault the whole request)
        let mut refused = vec![false; items.len()];
        {
            let mut demand = lock(&self.state.demand);
            let capacity = self.state.capacity();
            let per_sub = self.state.shared.config.max_tags_per_sub;
            let mut counts: HashMap<u32, usize> = HashMap::new();
            for handle in &demand.items {
                *counts.entry(handle.subscription_id).or_default() += 1;
            }
            for ((item, name), refused) in items.iter().zip(&names).zip(&mut refused) {
                let count = counts.entry(item.handle().subscription_id).or_default();
                let sampling = item.monitoring_mode() != MonitoringMode::Disabled;
                let polled = |name: &String| demand.counts.contains_key(name);
                if *count >= per_sub
                    || name
                        .as_ref()
                        .is_some_and(|n| sampling && !polled(n) && demand.counts.len() >= capacity)
                {
                    *refused = true;
                    continue;
                }
                *count += 1;
                demand.items.insert(item.handle());
                if let Some(name) = name {
                    demand
                        .monitored
                        .insert(item.handle(), (name.clone(), sampling));
                    demand.count(name, sampling);
                    if sampling {
                        wanted.push(name);
                    }
                }
            }
            self.state.sync(&mut demand);
        }
        let missing = self.state.want(&wanted, false).await;
        let space = address_space.read();
        for ((item, name), refused) in items.iter_mut().zip(&names).zip(refused) {
            if refused {
                item.set_status(StatusCode::BadTooManyMonitoredItems);
                continue;
            }
            let value = match name.as_ref().and_then(|n| missing.get(n)) {
                Some(status) => no_value(*status),
                None => space.read(
                    context,
                    item.item_to_monitor(),
                    0.0,
                    TimestampsToReturn::Both,
                ),
            };
            if value.status() != StatusCode::BadAttributeIdInvalid {
                item.set_initial_value(value);
            }
            item.set_status(StatusCode::Good);
        }
    }

    async fn set_monitoring_mode(
        &self,
        _context: &RequestContext,
        mode: MonitoringMode,
        items: &[&MonitoredItemRef],
    ) {
        let sampling = mode != MonitoringMode::Disabled;
        let mut demand = lock(&self.state.demand);
        for item in items {
            let Some((name, was)) = demand.monitored.get_mut(&item.handle()) else {
                continue;
            };
            if *was != sampling {
                *was = sampling;
                let name = name.clone();
                demand.count(&name, sampling);
            }
        }
        self.state.sync(&mut demand);
    }

    async fn delete_monitored_items(&self, _context: &RequestContext, items: &[&MonitoredItemRef]) {
        let mut demand = lock(&self.state.demand);
        for item in items {
            demand.items.remove(&item.handle());
            if let Some((name, true)) = demand.monitored.remove(&item.handle()) {
                demand.count(&name, false);
            }
        }
        self.state.sync(&mut demand);
    }

    async fn write(
        &self,
        context: &RequestContext,
        address_space: &opcua::sync::RwLock<AddressSpace>,
        nodes_to_write: &mut [&mut WriteNode],
    ) -> Result<(), StatusCode> {
        let token = self.state.token(&context.token);
        let mut waits = Vec::new();
        for (i, node) in nodes_to_write.iter_mut().enumerate() {
            match self.state.prepare(node.value()) {
                Ok(write) => {
                    let client = self.state.writer(token);
                    let var = self.state.var(&node.value().node_id).map(|v| v.name);
                    let wait = self.state.submit(client, write.name, write.value);
                    waits.push((i, var, write.element, wait));
                }
                Err(StatusCode::BadNotWritable)
                    if !address_space.read().node_exists(&node.value().node_id) =>
                {
                    node.set_status(StatusCode::BadNodeIdUnknown);
                }
                Err(status) => node.set_status(status),
            }
        }
        for (i, var, element, result) in waits {
            let status = match result.await {
                Ok(result) => {
                    if let (true, Some(var)) = (result.ok, var) {
                        self.state.written(var, element, result.value.clone()).await;
                    }
                    write_status(&result)
                }
                Err(_) => StatusCode::BadShutdown,
            };
            nodes_to_write[i].set_status(status);
        }
        Ok(())
    }
}

// ------------------------------------------------------------------------------------------------ authentication

/// Sessions authenticate with a token's name and secret, or anonymously when allowed (read only).
struct Auth {
    state: Arc<State>,
    anonymous: bool,
}

#[async_trait]
impl AuthManager for Auth {
    async fn authenticate_anonymous_token(&self, _endpoint: &ServerEndpoint) -> Result<(), Error> {
        if self.anonymous {
            Ok(())
        } else {
            Err(Error::new(
                StatusCode::BadIdentityTokenRejected,
                "anonymous sessions are off",
            ))
        }
    }

    async fn authenticate_username_identity_token(
        &self,
        _endpoint: &ServerEndpoint,
        username: &str,
        password: &Password,
    ) -> Result<UserToken, Error> {
        match self.state.shared.config.tokens.get(username) {
            Some(token) if constant_time_eq(token.secret.as_bytes(), password.get().as_bytes()) => {
                Ok(UserToken(format!("{TOKEN_PREFIX}{}", token.name)))
            }
            _ => Err(Error::new(
                StatusCode::BadUserAccessDenied,
                "unknown token or wrong secret",
            )),
        }
    }

    fn effective_user_access_level(
        &self,
        token: &UserToken,
        user_access_level: AccessLevel,
        node_id: &NodeId,
    ) -> AccessLevel {
        match self.state.var(node_id) {
            Some(var) if !self.state.may_write(token, &var.name) => {
                user_access_level - AccessLevel::CURRENT_WRITE
            }
            _ => user_access_level,
        }
    }

    fn user_token_policies(&self, endpoint: &ServerEndpoint) -> Vec<UserTokenPolicy> {
        let mut policies = Vec::new();
        if self.anonymous {
            policies.push(UserTokenPolicy {
                policy_id: UAString::from("anonymous"),
                token_type: UserTokenType::Anonymous,
                issued_token_type: UAString::null(),
                issuer_endpoint_url: UAString::null(),
                security_policy_uri: UAString::null(),
            });
        }
        policies.push(UserTokenPolicy {
            policy_id: user_pass_security_policy_id(endpoint),
            token_type: UserTokenType::UserName,
            issued_token_type: UAString::null(),
            issuer_endpoint_url: UAString::null(),
            // passwords are encrypted with the server certificate, also on a None endpoint
            security_policy_uri: UAString::from(SecurityPolicy::Basic256Sha256.to_uri()),
        });
        policies
    }
}

// ------------------------------------------------------------------------------------------------ the server

/// Binds the OPC UA port, if the config has an `[opcua]` table (port 0 picks a free port).
pub async fn bind(config: &crate::Config) -> Result<Option<TcpListener>, String> {
    let Some(opcua) = &config.opcua else {
        return Ok(None);
    };
    // async-opcua starts without a certificate it cannot read (only a log line): stop here instead
    let (cert, key) = (
        opcua.pki_dir.join(&opcua.cert),
        opcua.pki_dir.join(&opcua.key),
    );
    if cert.exists() || key.exists() {
        CertificateStore::read_cert(&cert).map_err(|e| format!("OPC UA certificate: {e}"))?;
        CertificateStore::read_pkey(&key).map_err(|e| format!("OPC UA private key: {e}"))?;
    }
    TcpListener::bind((opcua.host.as_str(), opcua.port))
        .await
        .map(Some)
        .map_err(|e| {
            format!(
                "cannot listen on {}:{} (OPC UA): {e}",
                opcua.host, opcua.port
            )
        })
}

/// A running OPC UA server.
pub struct Running {
    handle: opcua::server::ServerHandle,
    task: tokio::task::JoinHandle<()>,
}

impl Running {
    /// Closes the sessions and stops the server.
    pub async fn stop(self) {
        self.handle.cancel();
        let _ = self.task.await;
    }
}

fn endpoints(builder: ServerBuilder, cfg: &OpcuaConfig) -> ServerBuilder {
    let mut builder = builder;
    for policy in &cfg.security {
        let modes: &[(MessageSecurityMode, SecurityPolicy)] = if policy == "None" {
            &[(MessageSecurityMode::None, SecurityPolicy::None)]
        } else {
            &[
                (MessageSecurityMode::Sign, SecurityPolicy::Basic256Sha256),
                (
                    MessageSecurityMode::SignAndEncrypt,
                    SecurityPolicy::Basic256Sha256,
                ),
            ]
        };
        for (mode, policy) in modes {
            let mut endpoint = ServerEndpoint::new("/", *policy, *mode, &[]);
            if *policy == SecurityPolicy::None {
                endpoint.password_security_policy =
                    Some(SecurityPolicy::Basic256Sha256.to_str().into());
            }
            builder = builder.add_endpoint(format!("{policy}_{mode}"), endpoint);
        }
    }
    builder
}

/// The server's settings, before its node manager and authenticator.
fn settings(cfg: &OpcuaConfig, max_sessions: usize, port: u16) -> ServerBuilder {
    let mut builder = ServerBuilder::new()
        .application_name("ciplink-server")
        .application_uri(APPLICATION_URI)
        .product_uri(APPLICATION_URI)
        .host(cfg.host.clone())
        .port(port)
        .discovery_urls(vec!["/".to_owned()])
        .pki_dir(&cfg.pki_dir)
        .certificate_path(&cfg.cert)
        .private_key_path(&cfg.key)
        .create_sample_keypair(true)
        .trust_client_certs(cfg.trust_client_certs)
        .max_sessions(max_sessions)
        // a PublishRequest without a timeout hint has no timeout (Part 4, RequestHeader): it waits for the next
        // notification or keep-alive, however long the client's keep-alive interval (async-opcua's default
        // answers it with BadTimeout after 30 s, before a keep-alive interval longer than that ends)
        .publish_timeout_default_ms(PUBLISH_TIMEOUT.as_millis() as u64)
        // a subscription's publishing interval elapses on the first tick at or after it: at async-opcua's default
        // 100 ms tick a 100 ms interval takes 100 or 200 ms (timer jitter), about 150 ms on average, so keep-alives
        // came about 1.5 times later than the revised keep-alive count promises, and clients that watch for them
        // (asyncua) saw their subscriptions as stale
        .subscription_poll_interval_ms(SUBSCRIPTION_TICK.as_millis() as u64);
    // max_tags_per_sub is checked item by item in create_value_monitored_items: async-opcua's own check faults the
    // whole CreateMonitoredItems request, where OPC UA gives each item its status
    builder
        .limits_mut()
        .subscriptions
        .max_monitored_items_per_sub = 0;
    builder
}

/// Starts the OPC UA server of the config on `listener`, next to the tag service whose task `tx` sends to.
pub(crate) fn start(
    shared: Arc<Shared>,
    tx: mpsc::UnboundedSender<Msg>,
    next_id: Arc<AtomicU64>,
    listener: TcpListener,
) -> Result<Running, String> {
    let cfg = shared.config.opcua.clone().ok_or("no [opcua] table")?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let (events_tx, events) = mpsc::unbounded_channel();
    let pending = Arc::new(Mutex::new(HashMap::new()));
    let sink = Arc::new(OpcSink {
        events: events_tx,
        pending: Arc::clone(&pending),
    });
    let reader = next_id.fetch_add(1, Ordering::Relaxed);
    let state = Arc::new(State {
        shared: Arc::clone(&shared),
        tx: tx.clone(),
        next_id,
        ns: AtomicU16::new(0),
        reader,
        sink: Arc::clone(&sink),
        vars: RwLock::default(),
        demand: Mutex::default(),
        arrived: Notify::new(),
        writers: Mutex::default(),
        pending,
        next_write: AtomicU64::new(1),
        resync: Arc::default(),
    });
    let nodes_state = Arc::clone(&state);
    let nodes =
        InMemoryNodeManagerBuilder::new(move |context: ServerContext, space: &mut AddressSpace| {
            let ns = context
                .type_tree
                .write()
                .namespaces_mut()
                .add_namespace(NAMESPACE_URI);
            space.add_namespace(NAMESPACE_URI, ns);
            nodes_state.ns.store(ns, Ordering::Relaxed);
            TagNodes { state: nodes_state }
        });
    let builder = settings(&cfg, shared.config.max_sessions, port)
        .with_node_manager(nodes)
        .with_authenticator(Arc::new(Auth {
            state: Arc::clone(&state),
            anonymous: cfg.anonymous,
        }));
    let (server, handle) = endpoints(builder, &cfg).build()?;
    let manager: Arc<Manager> = handle
        .node_managers()
        .get_of_type::<Manager>()
        .ok_or("the OPC UA node manager is missing")?;
    let token = TokenConfig {
        name: "opcua".into(),
        ..Default::default()
    };
    tx.send(Msg::Open(reader, token, sink as Arc<dyn Sink>))
        .map_err(|_| "the tag service has stopped".to_owned())?;
    let subscriptions = Arc::clone(handle.subscriptions());
    let task = tokio::spawn(async move {
        let apply = tokio::spawn(apply(Arc::clone(&state), manager, subscriptions, events));
        let expire = tokio::spawn(expire(state));
        if let Err(err) = server.run_with(listener).await {
            log::error!("OPC UA server: {err}");
        }
        apply.abort();
        expire.abort();
    });
    log::info!("OPC UA on opc.tcp://{}:{port}/", cfg.host);
    Ok(Running { handle, task })
}

/// Drops the read leases that ran out, every second.
async fn expire(state: Arc<State>) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    loop {
        tick.tick().await;
        let mut demand = lock(&state.demand);
        state.sync(&mut demand);
    }
}

/// Applies what the service sends: values to the variables (and the monitored items), and new tag tables to the
/// address space.
async fn apply(
    state: Arc<State>,
    manager: Arc<Manager>,
    subscriptions: Arc<opcua::server::SubscriptionCache>,
    mut events: mpsc::UnboundedReceiver<Event>,
) {
    let mut built: HashMap<String, (Arc<Structure>, Vec<NodeId>)> = HashMap::new();
    let mut latest: HashMap<String, Entry> = HashMap::new();
    rebuild(&state, &manager, &mut built, &latest);
    while let Some(event) = events.recv().await {
        match event {
            Event::Values(entries) => {
                let mut values = Vec::new();
                let mut names = Vec::new();
                {
                    let demand = lock(&state.demand);
                    latest.retain(|name, _| demand.subscribed.contains(name));
                    let vars = state.vars.read().unwrap_or_else(PoisonError::into_inner);
                    for (name, entry) in entries {
                        if !demand.subscribed.contains(&name) {
                            continue;
                        }
                        let id = NodeId::new(state.ns(), name.clone());
                        if let Some(var) = vars.get(&id) {
                            values.push((id, data_value(&entry, var)));
                        }
                        names.push(name.clone());
                        latest.insert(name, entry);
                    }
                }
                let _ = manager.set_values(
                    &subscriptions,
                    values.iter().map(|(id, v)| (id, None, v.clone())),
                );
                // only now: a read that finds the tag in `have` must find its value in the address space
                {
                    let mut demand = lock(&state.demand);
                    for name in names {
                        if demand.subscribed.contains(&name) {
                            demand.have.insert(name);
                        }
                    }
                }
                state.arrived.notify_waiters();
            }
            Event::Written {
                var,
                element,
                value,
                done,
            } => {
                // only a polled tag: another's variable is not read from the address space
                let id = NodeId::new(state.ns(), var.clone());
                let found = lock(&state.demand).subscribed.contains(&var);
                let tag = found.then(|| state.var(&id)).flatten();
                if let Some(tag) = tag
                    && let Some(entry) = written_entry(latest.get(&var), &tag, element, value)
                {
                    let _ = manager.set_values(
                        &subscriptions,
                        [(&id, None, data_value(&entry, &tag))].into_iter(),
                    );
                    latest.insert(var, entry);
                }
                let _ = done.send(());
            }
            Event::Rebuild => rebuild(&state, &manager, &mut built, &latest),
        }
    }
}

/// Rebuilds the folder of each PLC whose tag table changed; the latest values go back into the new variables.
fn rebuild(
    state: &State,
    manager: &Manager,
    built: &mut HashMap<String, (Arc<Structure>, Vec<NodeId>)>,
    latest: &HashMap<String, Entry>,
) {
    for (plc, worker) in &state.shared.workers {
        let structure = worker.structure();
        if built
            .get(plc)
            .is_some_and(|(s, _)| Arc::ptr_eq(s, &structure))
        {
            continue;
        }
        let mut space = manager.address_space().write();
        let old = built.remove(plc).map(|(_, ids)| ids).unwrap_or_default();
        for id in &old {
            space.delete(id, true);
        }
        let mut build = Build {
            ns: state.ns(),
            plc,
            catalog: &structure.catalog,
            shared: &state.shared,
            space: &mut space,
            ids: Vec::new(),
            vars: HashMap::new(),
        };
        build.tags();
        let (ids, vars) = (build.ids, build.vars);
        for (id, var) in &vars {
            if let (Some(entry), Some(NodeType::Variable(v))) =
                (latest.get(&var.name), space.find_mut(id))
            {
                v.set_data_value(data_value(entry, var));
            }
        }
        {
            let mut all = state.vars.write().unwrap_or_else(PoisonError::into_inner);
            for id in &old {
                all.remove(id);
            }
            all.extend(vars);
        }
        drop(space);
        log::debug!("OPC UA: PLC {plc}: {} nodes", ids.len());
        built.insert(plc.clone(), (structure, ids));
    }
}

#[cfg(test)]
#[path = "opcua_tests.rs"]
mod opcua_tests;
