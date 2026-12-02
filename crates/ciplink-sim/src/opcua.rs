//! An OPC UA server with a small address space, for testing the OPC UA client in every language: built on the
//! async-opcua server, behind a TCP relay that can cut every connection (to test reconnects).
//!
//! Configured from JSON (a top-level `"opcua"` key, or the object alone):
//!
//! ```json
//! {"opcua": {
//!   "namespace": "urn:ciplink:sim",
//!   "users": {"operator": "secret"},
//!   "anonymous": true,
//!   "variables": [
//!     {"name": "Line1.Speed", "type": "Double", "value": 1.5},
//!     {"name": "Line1.Count", "type": "Int32", "value": 3, "writable": false},
//!     {"name": "Line1.Recipe", "type": "Int16", "value": [1, 2, 3]},
//!     {"name": "Line1.Any", "type": "Int32", "value": 5, "untyped": true}
//!   ],
//!   "max_nodes_per_read": 100,
//!   "max_nodes_per_write": 100
//! }}
//! ```
//!
//! A variable `Line1.Speed` is the node `ns=<namespace>;s=Line1.Speed`, organized by the folder
//! `ns=<namespace>;s=Line1` under the Objects folder; the namespace index is [`OpcUaSim::namespace`] (2).
//! Types are the OPC UA built-in names: Boolean, SByte, Byte, Int16, UInt16, Int32, UInt32, Int64, UInt64, Float,
//! Double, String, DateTime (RFC 3339 text), ByteString (hex text); a JSON array value makes an array variable.
//! An `untyped` variable declares the DataType BaseDataType (its value still has the type given). The optional
//! `max_nodes_per_read` and `max_nodes_per_write` set the server's operation limits.
//! Endpoints: security None, and Basic256Sha256 with Sign and SignAndEncrypt; any client certificate is trusted.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use indexmap::IndexMap;
use opcua::crypto::SecurityPolicy;
use opcua::server::address_space::{AccessLevel, VariableBuilder};
use opcua::server::diagnostics::NamespaceMetadata;
use opcua::server::node_manager::memory::{SimpleNodeManager, simple_node_manager};
use opcua::server::{ANONYMOUS_USER_TOKEN_ID, ServerBuilder, ServerHandle, ServerUserToken};
use opcua::types::{
    Array, ByteString, DataTypeId, DataValue, DateTime, MessageSecurityMode, NodeId, ObjectId,
    StatusCode, TimestampsToReturn, Variant, VariantScalarTypeId,
};
use serde::Deserialize;
use serde_json::{Value as Json, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Runtime;
use tokio::task::AbortHandle;

/// One variable of the address space.
#[derive(Clone, Debug, Deserialize)]
pub struct OpcUaVariable {
    /// Dotted name: the parts before the last dot are folders.
    pub name: String,
    /// Built-in type name (`"Double"`).
    #[serde(rename = "type")]
    pub data_type: String,
    /// Initial value; an array makes an array variable. Default: zero, false or empty.
    #[serde(default)]
    pub value: Json,
    /// Clients may write it. Default true.
    #[serde(default = "yes")]
    pub writable: bool,
    /// Declare the DataType BaseDataType instead of the value's type. Default false.
    #[serde(default)]
    pub untyped: bool,
}

fn yes() -> bool {
    true
}

fn default_namespace() -> String {
    "urn:ciplink:sim".into()
}

/// The configuration of an [`OpcUaSim`].
#[derive(Clone, Debug, Deserialize)]
pub struct OpcUaSimConfig {
    /// The namespace URI of the variables. Default `urn:ciplink:sim`.
    #[serde(default = "default_namespace")]
    pub namespace: String,
    /// Username / password identities.
    #[serde(default)]
    pub users: IndexMap<String, String>,
    /// Anonymous sessions are allowed. Default true.
    #[serde(default = "yes")]
    pub anonymous: bool,
    /// The variables.
    #[serde(default)]
    pub variables: Vec<OpcUaVariable>,
    /// The server's MaxNodesPerRead; None: the library's default.
    #[serde(default)]
    pub max_nodes_per_read: Option<usize>,
    /// The server's MaxNodesPerWrite; None: the library's default.
    #[serde(default)]
    pub max_nodes_per_write: Option<usize>,
}

impl OpcUaSimConfig {
    /// The configuration in `text`: an object with an `"opcua"` key, or the object itself.
    pub fn from_json(text: &str) -> Result<Self, String> {
        let json: Json = serde_json::from_str(text).map_err(|e| format!("invalid JSON: {e}"))?;
        let inner = json.get("opcua").cloned().unwrap_or(json);
        serde_json::from_value(inner).map_err(|e| format!("invalid OPC UA config: {e}"))
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The TCP relay in front of the server.
struct Relay {
    refuse: AtomicBool,
    connections: Mutex<Vec<AbortHandle>>,
    /// Where the server listens (it changes when the server restarts).
    target: Mutex<SocketAddr>,
    /// Write requests seen since the fault was set, and the one (1 = the first) from which the connection that
    /// carried it gets no more replies; 0: off.
    writes: AtomicU64,
    mute_from_write: AtomicU64,
}

/// The type of a WriteRequest (its binary encoding id, 673) as a security None message starts its body with.
const WRITE_REQUEST: [u8; 4] = [0x01, 0x00, 0xA1, 0x02];
/// Where that type is in a MSG chunk: after the message header (8 bytes), the channel id and token id (4 + 4) and
/// the sequence header (4 + 4).
const BODY_TYPE_AT: usize = 24;

impl Relay {
    async fn run(self: Arc<Self>, listener: TcpListener) {
        loop {
            let Ok((inbound, _)) = listener.accept().await else {
                continue;
            };
            if self.refuse.load(Ordering::SeqCst) {
                continue; // dropped: closed at once
            }
            let target = *lock(&self.target);
            let relay = Arc::clone(&self);
            let task = tokio::spawn(async move {
                if let Ok(outbound) = TcpStream::connect(target).await {
                    let (from_client, to_client) = inbound.into_split();
                    let (from_server, to_server) = outbound.into_split();
                    let mute = AtomicBool::new(false);
                    tokio::select! {
                        _ = relay.requests(from_client, to_server, &mute) => {}
                        _ = replies(from_server, to_client, &mute) => {}
                    }
                }
            });
            let mut connections = lock(&self.connections);
            connections.retain(|c| !c.is_finished());
            connections.push(task.abort_handle());
        }
    }

    /// Forwards the client's messages chunk by chunk, counting the write requests (security None only).
    async fn requests(
        &self,
        mut from: impl AsyncRead + Unpin,
        mut to: impl AsyncWrite + Unpin,
        mute: &AtomicBool,
    ) -> std::io::Result<()> {
        loop {
            let mut chunk = vec![0u8; 8];
            from.read_exact(&mut chunk).await?;
            let len = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]) as usize;
            chunk.resize(len.max(8), 0);
            from.read_exact(&mut chunk[8..]).await?;
            if chunk.starts_with(b"MSG")
                && chunk.get(BODY_TYPE_AT..BODY_TYPE_AT + 4) == Some(&WRITE_REQUEST[..])
            {
                let n = self.writes.fetch_add(1, Ordering::SeqCst) + 1;
                let from_write = self.mute_from_write.load(Ordering::SeqCst);
                if from_write != 0 && n >= from_write {
                    mute.store(true, Ordering::SeqCst);
                }
            }
            to.write_all(&chunk).await?;
        }
    }

    fn close_all(&self) {
        for c in lock(&self.connections).drain(..) {
            c.abort();
        }
    }
}

/// Forwards the server's bytes to the client, or drops them once muted.
async fn replies(
    mut from: impl AsyncRead + Unpin,
    mut to: impl AsyncWrite + Unpin,
    mute: &AtomicBool,
) -> std::io::Result<()> {
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = from.read(&mut buf).await?;
        if n == 0 {
            return Ok(());
        }
        if !mute.load(Ordering::SeqCst) {
            to.write_all(&buf[..n]).await?;
        }
    }
}

/// Keypair creation in the shared PKI directory is not safe in parallel.
static BUILD_LOCK: Mutex<()> = Mutex::new(());

/// Builds and starts the server on a free internal port, advertising `public_addr` (the relay).
fn start(rt: &Runtime, config: &OpcUaSimConfig, public_addr: SocketAddr) -> Result<Server, String> {
    // the server starts tasks as it is built
    let _context = rt.enter();
    let internal = rt
        .block_on(TcpListener::bind("127.0.0.1:0"))
        .map_err(|e| format!("cannot listen: {e}"))?;
    let internal_addr = internal.local_addr().map_err(|e| e.to_string())?;

    let mut tokens: Vec<String> = Vec::new();
    if config.anonymous {
        tokens.push(ANONYMOUS_USER_TOKEN_ID.to_string());
    }
    let mut builder = ServerBuilder::new()
        .application_name("ciplink-sim")
        .application_uri("urn:ciplink:sim:server")
        .product_uri("urn:ciplink:sim")
        .create_sample_keypair(true)
        .pki_dir(std::env::temp_dir().join("ciplink-sim-opcua-pki"))
        .trust_client_certs(true)
        .host(public_addr.ip().to_string())
        .port(public_addr.port())
        .discovery_urls(vec![format!("opc.tcp://{public_addr}/")])
        .with_node_manager(simple_node_manager(
            NamespaceMetadata {
                namespace_uri: config.namespace.clone(),
                ..Default::default()
            },
            "ciplink-sim",
        ));
    if let Some(n) = config.max_nodes_per_read {
        builder.limits_mut().operational.max_nodes_per_read = n;
    }
    if let Some(n) = config.max_nodes_per_write {
        builder.limits_mut().operational.max_nodes_per_write = n;
    }
    for (user, pass) in &config.users {
        let id = format!("user_{user}");
        builder = builder.add_user_token(&id, ServerUserToken::user_pass(user.as_str(), pass));
        tokens.push(id);
    }
    let tokens: Vec<&str> = tokens.iter().map(String::as_str).collect();
    for (id, policy, mode) in [
        ("none", SecurityPolicy::None, MessageSecurityMode::None),
        (
            "basic256sha256_sign",
            SecurityPolicy::Basic256Sha256,
            MessageSecurityMode::Sign,
        ),
        (
            "basic256sha256_sign_encrypt",
            SecurityPolicy::Basic256Sha256,
            MessageSecurityMode::SignAndEncrypt,
        ),
    ] {
        builder = builder.add_endpoint(id, ("/", policy, mode, tokens.as_slice()));
    }
    let (server, handle) = {
        let _lock = lock(&BUILD_LOCK);
        builder.build()?
    };
    rt.spawn(server.run_with(internal));
    // run_with advertises the port it listens on: once it has, advertise the relay's instead, so clients
    // connect through the relay
    let info = Arc::clone(handle.info());
    let started = std::time::Instant::now();
    while info.port.load(Ordering::SeqCst) != internal_addr.port() {
        if started.elapsed() > std::time::Duration::from_secs(10) {
            return Err("the server did not start".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    info.port.store(public_addr.port(), Ordering::SeqCst);

    let manager = handle
        .node_managers()
        .get_of_type::<SimpleNodeManager>()
        .ok_or("no node manager")?;
    let namespace = handle
        .get_namespace_index(&config.namespace)
        .ok_or("namespace not registered")?;
    let mut nodes = IndexMap::new();
    {
        let mut space = manager.address_space().write();
        let mut folders: IndexMap<String, NodeId> = IndexMap::new();
        for v in &config.variables {
            let t = scalar_type(&v.data_type)?;
            let value = variant(t, &v.value)?;
            let parts: Vec<&str> = v.name.split('.').collect();
            let mut parent: NodeId = ObjectId::ObjectsFolder.into();
            for depth in 1..parts.len() {
                let path = parts[..depth].join(".");
                if let Some(id) = folders.get(&path) {
                    parent = id.clone();
                    continue;
                }
                let id = NodeId::new(namespace, path.clone());
                space.add_folder(&id, parts[depth - 1], parts[depth - 1], &parent);
                folders.insert(path, id.clone());
                parent = id;
            }
            let id = NodeId::new(namespace, v.name.clone());
            let leaf = parts.last().copied().unwrap_or_default();
            let access = if v.writable {
                AccessLevel::CURRENT_READ | AccessLevel::CURRENT_WRITE
            } else {
                AccessLevel::CURRENT_READ
            };
            let data_type = if v.untyped {
                NodeId::new(0, DataTypeId::BaseDataType as u32)
            } else {
                NodeId::new(0, t as u32)
            };
            let mut b = VariableBuilder::new(&id, leaf, leaf)
                .data_type(data_type)
                .access_level(access)
                .user_access_level(access)
                .organized_by(parent);
            if let Variant::Array(a) = &value {
                b = b.value_rank(1).array_dimensions(&[a.values.len() as u32]);
            } else {
                b = b.value_rank(-1);
            }
            b.value(value).insert(&mut *space);
            nodes.insert(v.name.clone(), (id, t));
        }
    }
    Ok(Server {
        handle,
        manager,
        nodes,
        namespace,
        internal: internal_addr,
    })
}

/// A running OPC UA server. Dropping it stops the server.
pub struct OpcUaSim {
    /// Runs the server and the relay; dropped last.
    rt: Runtime,
    config: OpcUaSimConfig,
    server: Server,
    addr: SocketAddr,
    relay: Arc<Relay>,
}

/// The server behind the relay.
struct Server {
    handle: ServerHandle,
    manager: Arc<SimpleNodeManager>,
    nodes: IndexMap<String, (NodeId, VariantScalarTypeId)>,
    namespace: u16,
    /// Where it listens.
    internal: SocketAddr,
}

fn scalar_type(name: &str) -> Result<VariantScalarTypeId, String> {
    use VariantScalarTypeId as T;
    Ok(match name {
        "Boolean" => T::Boolean,
        "SByte" => T::SByte,
        "Byte" => T::Byte,
        "Int16" => T::Int16,
        "UInt16" => T::UInt16,
        "Int32" => T::Int32,
        "UInt32" => T::UInt32,
        "Int64" => T::Int64,
        "UInt64" => T::UInt64,
        "Float" => T::Float,
        "Double" => T::Double,
        "String" => T::String,
        "DateTime" => T::DateTime,
        "ByteString" => T::ByteString,
        other => return Err(format!("unknown OPC UA type {other:?}")),
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
        .collect()
}

/// A JSON value as a variant of type `t` (an array for a JSON array).
fn variant(t: VariantScalarTypeId, j: &Json) -> Result<Variant, String> {
    use VariantScalarTypeId as T;
    if let Json::Array(items) = j {
        let values = items
            .iter()
            .map(|item| variant(t, item))
            .collect::<Result<Vec<_>, _>>()?;
        let array = Array::new(t, values).map_err(|e| format!("{e:?}"))?;
        return Ok(Variant::Array(Box::new(array)));
    }
    let bad = || format!("{j} is not a {t:?}");
    let int = || -> Result<i128, String> {
        match j {
            Json::Null => Ok(0),
            _ => j
                .as_i64()
                .map(i128::from)
                .or_else(|| j.as_u64().map(i128::from))
                .ok_or_else(bad),
        }
    };
    let float = || match j {
        Json::Null => Ok(0.0),
        _ => j.as_f64().ok_or_else(bad),
    };
    let text = || match j {
        Json::Null => Ok(String::new()),
        _ => j.as_str().map(str::to_owned).ok_or_else(bad),
    };
    let fit = |e| format!("{j} does not fit {t:?}: {e}");
    Ok(match t {
        T::Boolean => Variant::Boolean(match j {
            Json::Null => false,
            _ => j.as_bool().ok_or_else(bad)?,
        }),
        T::SByte => Variant::SByte(int()?.try_into().map_err(fit)?),
        T::Byte => Variant::Byte(int()?.try_into().map_err(fit)?),
        T::Int16 => Variant::Int16(int()?.try_into().map_err(fit)?),
        T::UInt16 => Variant::UInt16(int()?.try_into().map_err(fit)?),
        T::Int32 => Variant::Int32(int()?.try_into().map_err(fit)?),
        T::UInt32 => Variant::UInt32(int()?.try_into().map_err(fit)?),
        T::Int64 => Variant::Int64(int()?.try_into().map_err(fit)?),
        T::UInt64 => Variant::UInt64(int()?.try_into().map_err(fit)?),
        T::Float => Variant::Float(float()? as f32),
        T::Double => Variant::Double(float()?),
        T::String => Variant::from(text()?),
        T::DateTime => {
            let s = text()?;
            Variant::from(if s.is_empty() {
                DateTime::epoch()
            } else {
                DateTime::parse_from_rfc3339(&s).map_err(|e| format!("{s:?}: {e}"))?
            })
        }
        T::ByteString => Variant::ByteString(ByteString::from(unhex(&text()?).ok_or_else(bad)?)),
        other => return Err(format!("{other:?} variables are not supported")),
    })
}

/// A variant as JSON: numbers, booleans, strings (DateTime as RFC 3339, ByteString as hex), arrays.
fn json_of(v: &Variant) -> Json {
    match v {
        Variant::Boolean(b) => json!(b),
        Variant::SByte(x) => json!(x),
        Variant::Byte(x) => json!(x),
        Variant::Int16(x) => json!(x),
        Variant::UInt16(x) => json!(x),
        Variant::Int32(x) => json!(x),
        Variant::UInt32(x) => json!(x),
        Variant::Int64(x) => json!(x),
        Variant::UInt64(x) => json!(x),
        Variant::Float(x) => json!(x),
        Variant::Double(x) => json!(x),
        Variant::String(s) => json!(s.as_ref()),
        Variant::DateTime(d) => json!(d.to_rfc3339()),
        Variant::ByteString(b) => json!(hex(b.value.as_deref().unwrap_or_default())),
        Variant::Array(a) => Json::Array(a.values.iter().map(json_of).collect()),
        _ => Json::Null,
    }
}

impl OpcUaSim {
    /// Starts the server on `addr` (`127.0.0.1:0` for a free port).
    pub fn serve(config: &OpcUaSimConfig, addr: &str) -> Result<Self, String> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("ciplink-sim-opcua")
            .enable_all()
            .build()
            .map_err(|e| format!("cannot start the runtime: {e}"))?;
        let public = rt
            .block_on(TcpListener::bind(addr))
            .map_err(|e| format!("cannot listen on {addr}: {e}"))?;
        let public_addr = public.local_addr().map_err(|e| e.to_string())?;
        let server = start(&rt, config, public_addr)?;
        let relay = Arc::new(Relay {
            refuse: AtomicBool::new(false),
            connections: Mutex::new(Vec::new()),
            target: Mutex::new(server.internal),
            writes: AtomicU64::new(0),
            mute_from_write: AtomicU64::new(0),
        });
        rt.spawn(Arc::clone(&relay).run(public));
        Ok(OpcUaSim {
            rt,
            config: config.clone(),
            server,
            addr: public_addr,
            relay,
        })
    }

    /// Restarts the server, as a power cycle would: every session and subscription is gone, the variables have
    /// their configured values again and new subscription ids start from 1. Clients reconnect to the same URL.
    pub fn restart(&mut self) -> Result<(), String> {
        self.server.handle.cancel();
        let server = start(&self.rt, &self.config, self.addr)?;
        *lock(&self.relay.target) = server.internal;
        self.relay.close_all();
        self.server = server;
        Ok(())
    }

    /// Where clients connect.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The endpoint URL, `opc.tcp://127.0.0.1:PORT/`.
    pub fn url(&self) -> String {
        format!("opc.tcp://{}/", self.addr)
    }

    /// The namespace index of the variables.
    pub fn namespace(&self) -> u16 {
        self.server.namespace
    }

    /// The NodeId string of a variable: `ns=2;s=Line1.Speed`.
    pub fn node_id(&self, name: &str) -> String {
        format!("ns={};s={name}", self.server.namespace)
    }

    fn node(&self, name: &str) -> Result<&(NodeId, VariantScalarTypeId), String> {
        self.server
            .nodes
            .get(name)
            .ok_or_else(|| format!("no variable {name:?}"))
    }

    /// The value of a variable as JSON.
    pub fn value(&self, name: &str) -> Result<Json, String> {
        let (id, _) = self.node(name)?;
        let space = self.server.manager.address_space().read();
        let Some(opcua::server::address_space::NodeType::Variable(v)) = space.find(id) else {
            return Err(format!("no variable {name:?}"));
        };
        let dv = v.value(
            TimestampsToReturn::Neither,
            &Default::default(),
            &Default::default(),
            0.0,
        );
        Ok(dv.value.as_ref().map(json_of).unwrap_or(Json::Null))
    }

    /// Sets a variable, notifying its monitored items.
    pub fn set(&self, name: &str, value: &Json) -> Result<(), String> {
        let (id, t) = self.node(name)?;
        let value = variant(*t, value)?;
        self.server
            .manager
            .set_value(
                self.server.handle.subscriptions(),
                id,
                None,
                DataValue::new_now(value),
            )
            .map_err(|e: StatusCode| e.to_string())
    }

    /// Closes every client connection now (the server keeps the sessions, so clients can reactivate them).
    pub fn close_connections(&self) {
        self.relay.close_all();
    }

    /// While true, new connections are closed at once.
    pub fn refuse_connections(&self, refuse: bool) {
        self.relay.refuse.store(refuse, Ordering::SeqCst);
    }

    /// From the `n`th write request on (1: the next one), the connection that carries it gets no more replies: the
    /// server applies the write and the client hears nothing. 0 turns it off. Security None connections only.
    pub fn drop_replies_from_write(&self, n: u64) {
        self.relay.writes.store(0, Ordering::SeqCst);
        self.relay.mute_from_write.store(n, Ordering::SeqCst);
    }

    /// One command of the binary's standard input (see `ciplink-sim --help`).
    pub fn command(&self, request: &Json) -> Result<Json, String> {
        let name = || {
            request
                .get("name")
                .and_then(Json::as_str)
                .ok_or("name is missing")
        };
        match request
            .get("cmd")
            .and_then(Json::as_str)
            .unwrap_or_default()
        {
            "value" => self.value(name()?),
            "set" => {
                self.set(name()?, request.get("value").unwrap_or(&Json::Null))?;
                Ok(Json::Null)
            }
            "fault" => {
                let fault = request.get("fault").cloned().unwrap_or(Json::Null);
                if fault.get("close_connections").and_then(Json::as_bool) == Some(true) {
                    self.close_connections();
                }
                if let Some(refuse) = fault.get("refuse_connections").and_then(Json::as_bool) {
                    self.refuse_connections(refuse);
                }
                if let Some(n) = fault.get("drop_replies_from_write").and_then(Json::as_u64) {
                    self.drop_replies_from_write(n);
                }
                Ok(Json::Null)
            }
            "clear_faults" => {
                self.refuse_connections(false);
                self.drop_replies_from_write(0);
                Ok(Json::Null)
            }
            other => Err(format!("unknown command {other:?}")),
        }
    }
}

impl Drop for OpcUaSim {
    fn drop(&mut self) {
        self.server.handle.cancel();
        self.relay.close_all();
    }
}
