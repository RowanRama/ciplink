//! [`NativeDriver`]: every driver kind behind one class, and its subscriptions.

use ciplink::browse::{Node, PortInfo};
use ciplink::cip::{CipDriver, CipOptions, GenericMessage as CoreMessage, RoutePath};
use ciplink::epath::LogicalValue;
use ciplink::logix::auth::LogixMetadataCredentials;
use ciplink::logix::driver::{LogixDriver, LogixOptions};
use ciplink::logix::metadata::TextEncoding;
use ciplink::logix::trend::TrendOptions;
use ciplink::logix::types::WithProbes;
use ciplink::modbus::{ModbusDriver, ModbusOptions, TagMap, modbus_connector};
use ciplink::opcua::{OpcUaDriver, OpcUaOptions};
use ciplink::prelude::*;
use ciplink::s7::{S7Driver, S7Options};
use ciplink::s7plus::{S7PlusDriver, S7PlusOptions};
use ciplink::session::{SessionOptions, SubscribeOptions, Subscription};
use ciplink::slc::driver::SlcDriver;
use ciplink::transport::tcp_connector;
use ciplink::{CommKind, Driver, Error, Value};
use napi::bindgen_prelude::{Buffer, Either, PromiseRaw};
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};
use napi::{Env, Result, Status};
use napi_derive::napi;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value as Json, json};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::extras::NativeTrend;
use crate::value::{In, JsChanges, JsTag};
use crate::{CancelToken, blocking, core_err, internal, invalid, to_json, unsupported};

/// The driver behind a [`NativeDriver`].
enum Kind {
    Logix(Box<LogixDriver>),
    Slc(Box<SlcDriver>),
    Cip(Box<CipDriver>),
    Modbus(Box<ModbusDriver>),
    S7Plus(Box<S7PlusDriver>),
    S7(Box<S7Driver>),
    OpcUa(Box<OpcUaDriver>),
}

/// Runs `$body` with `$d` the driver of a CIP kind (Logix, SLC, plain CIP); the other kinds are unsupported. A
/// macro, not a function: the `Cip` trait's methods are generic, so the trait cannot be a `dyn`.
macro_rules! cip {
    ($kind:expr, $what:literal, |$d:ident| $body:expr) => {
        match $kind {
            Kind::Logix($d) => $body,
            Kind::Slc($d) => $body,
            Kind::Cip($d) => $body,
            _ => Err(unsupported($what)),
        }
    };
}

impl Kind {
    /// The driver as a session driver; the plain CIP driver has no session.
    fn session(&self, what: &str) -> Result<&dyn Driver> {
        Ok(match self {
            Kind::Logix(d) => d.as_ref(),
            Kind::Slc(d) => d.as_ref(),
            Kind::Modbus(d) => d.as_ref(),
            Kind::S7Plus(d) => d.as_ref(),
            Kind::S7(d) => d.as_ref(),
            Kind::OpcUa(d) => d.as_ref(),
            Kind::Cip(_) => return Err(unsupported(what)),
        })
    }

    fn logix(&self, what: &str) -> Result<&LogixDriver> {
        match self {
            Kind::Logix(d) => Ok(d),
            _ => Err(unsupported(what)),
        }
    }

    fn slc(&self, what: &str) -> Result<&SlcDriver> {
        match self {
            Kind::Slc(d) => Ok(d),
            _ => Err(unsupported(what)),
        }
    }

    fn modbus(&self, what: &str) -> Result<&ModbusDriver> {
        match self {
            Kind::Modbus(d) => Ok(d),
            _ => Err(unsupported(what)),
        }
    }

    fn s7plus(&self, what: &str) -> Result<&S7PlusDriver> {
        match self {
            Kind::S7Plus(d) => Ok(d),
            _ => Err(unsupported(what)),
        }
    }
}

// ------------------------------------------------------------------------------------------------ options

/// The keys of each kind's options object (as the core's JSON shape: snake_case).
const SESSION_KEYS: &[&str] = &[
    "reconnect",
    "reconnect_min",
    "reconnect_max",
    "keep_alive",
    "max_queue",
    "request_deadline",
    "hex_dump",
];
const CIP_KEYS: &[&str] = &["socket_timeout", "connection_size"];
const LOGIX_KEYS: &[&str] = &[
    "init_tags",
    "init_program_tags",
    "tag_namespace_filter",
    "lazy_tags",
    "tag_cache_file",
];
const MODBUS_KEYS: &[&str] = &[
    "map_file",
    "map_csv",
    "socket_timeout",
    "max_registers",
    "max_bits",
    "max_gap",
    "word_order",
    "write_multiple",
    "keep_alive_address",
];
const S7PLUS_KEYS: &[&str] = &["socket_timeout", "init_tags", "tls_fingerprint"];
const S7_KEYS: &[&str] = &[
    "socket_timeout",
    "rack",
    "slot",
    "connection_type",
    "local_tsap",
    "remote_tsap",
    "pdu_size",
    "max_items",
];
const OPCUA_KEYS: &[&str] = &[
    "security_policy",
    "security_mode",
    "username",
    "password",
    "certificate_path",
    "private_key_path",
    "pki_dir",
    "trust_server_certs",
    "timeout",
];

/// A snake_case key as the JavaScript caller wrote it (the package turns `tlsFingerprint` into `tls_fingerprint`).
fn camel(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    let mut upper = false;
    for c in key.chars() {
        match c {
            '_' => upper = true,
            c if upper => {
                out.extend(c.to_uppercase());
                upper = false;
            }
            c => out.push(c),
        }
    }
    out
}

/// Refuses a key of `o` that is in none of `known`: serde ignores unknown keys, so a misspelt option (a certificate
/// pin, say) would otherwise be dropped without a word. The message names the key and the ones the kind takes.
fn check_keys(o: &Map<String, Json>, driver: &str, known: &[&[&str]]) -> Result<()> {
    match o
        .keys()
        .find(|k| !known.iter().any(|list| list.contains(&k.as_str())))
    {
        None => Ok(()),
        Some(key) => {
            let all: Vec<String> = known.concat().into_iter().map(camel).collect();
            Err(invalid(format!(
                "unknown option {} (the {driver} options are {})",
                camel(key),
                all.join(", ")
            )))
        }
    }
}

fn parse<T: DeserializeOwned>(o: &Map<String, Json>) -> Result<T> {
    serde_json::from_value(Json::Object(o.clone())).map_err(|e| invalid(format!("options: {e}")))
}

/// `base` with the keys of `o` it has replaced: for option types whose defaults depend on the driver.
fn overlay<T: Serialize + DeserializeOwned>(base: &T, o: &Map<String, Json>) -> Result<T> {
    let mut merged = match to_json(base)? {
        Json::Object(m) => m,
        _ => return Err(internal("options are not an object")),
    };
    for (key, value) in o {
        if merged.contains_key(key) {
            merged.insert(key.clone(), value.clone());
        }
    }
    parse(&merged)
}

fn session(o: &Map<String, Json>, base: &SessionOptions) -> Result<SessionOptions> {
    let s: SessionOptions = overlay(base, o)?;
    // 0 would refuse every request, open() included
    if s.max_queue == Some(0) {
        return Err(invalid("option maxQueue must be 1 or more, or null"));
    }
    Ok(s)
}

fn modbus_options(o: &Map<String, Json>) -> Result<ModbusOptions> {
    let text = |key: &str| match o.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(invalid(format!("option {key} must be a string"))),
    };
    let map = match (text("map_file")?, text("map_csv")?) {
        (Some(_), Some(_)) => return Err(invalid("pass mapFile or mapCsv, not both")),
        (Some(path), None) => Some(TagMap::load(path).map_err(core_err)?),
        (None, Some(csv)) => Some(TagMap::from_csv(csv).map_err(core_err)?),
        (None, None) => None,
    };
    let mut rest = o.clone();
    rest.remove("map_file");
    rest.remove("map_csv");
    Ok(ModbusOptions {
        map,
        ..parse(&rest)?
    })
}

fn make(kind: &str, path: &str, o: &Map<String, Json>) -> Result<Kind> {
    let defaults = SessionOptions::default();
    let known: (&str, &[&[&str]]) = match kind {
        "logix" => ("Logix", &[CIP_KEYS, LOGIX_KEYS, SESSION_KEYS]),
        "slc" => ("SLC", &[CIP_KEYS, SESSION_KEYS]),
        "cip" => ("CIP", &[CIP_KEYS]),
        "modbus" => ("Modbus", &[MODBUS_KEYS, SESSION_KEYS]),
        "s7plus" => ("S7comm-plus", &[S7PLUS_KEYS, SESSION_KEYS]),
        "s7" => ("S7", &[S7_KEYS, SESSION_KEYS]),
        "opcua" => ("OPC UA", &[OPCUA_KEYS, SESSION_KEYS]),
        other => return Err(invalid(format!("unknown driver kind {other:?}"))),
    };
    check_keys(o, known.0, known.1)?;
    let made = match kind {
        "logix" => Kind::Logix(Box::new(
            LogixDriver::with_session(
                path,
                parse::<LogixOptions>(o)?,
                session(o, &defaults)?,
                tcp_connector(),
            )
            .map_err(core_err)?,
        )),
        "slc" => Kind::Slc(Box::new(
            SlcDriver::with_session(
                path,
                overlay(&SlcDriver::default_options(), o)?,
                session(o, &defaults)?,
                tcp_connector(),
            )
            .map_err(core_err)?,
        )),
        "cip" => Kind::Cip(Box::new(
            CipDriver::new(path, overlay(&CipOptions::default(), o)?).map_err(core_err)?,
        )),
        "modbus" => {
            let base = ModbusDriver::default_session(path).map_err(core_err)?;
            Kind::Modbus(Box::new(
                ModbusDriver::with_session(
                    path,
                    modbus_options(o)?,
                    session(o, &base)?,
                    modbus_connector(),
                )
                .map_err(core_err)?,
            ))
        }
        "s7plus" => Kind::S7Plus(Box::new(
            S7PlusDriver::with_session(
                path,
                parse::<S7PlusOptions>(o)?,
                session(o, &S7PlusOptions::default_session())?,
            )
            .map_err(core_err)?,
        )),
        "s7" => {
            let options = parse::<S7Options>(o)?;
            if options.pdu_size < 64 {
                return Err(invalid("option pduSize must be 64 to 65535"));
            }
            Kind::S7(Box::new(
                S7Driver::with_session(path, options, session(o, &defaults)?).map_err(core_err)?,
            ))
        }
        "opcua" => Kind::OpcUa(Box::new(
            OpcUaDriver::with_session(path, parse::<OpcUaOptions>(o)?, session(o, &defaults)?)
                .map_err(core_err)?,
        )),
        other => return Err(invalid(format!("unknown driver kind {other:?}"))),
    };
    Ok(made)
}

// ------------------------------------------------------------------------------------------------ JSON

fn port_json(p: &PortInfo) -> Json {
    json!({
        "number": p.number,
        "type": p.port_type,
        "type_name": p.type_name(),
        "name": p.name,
        "address": p.address,
        "ip": p.ip.map(|(ip, _)| ip.to_string()),
        "netmask": p.ip.map(|(_, mask)| mask.to_string()),
        "nodes": p.nodes(),
    })
}

fn node_json(n: &Node) -> Result<Json> {
    let identity = match &n.identity {
        Some(id) => to_json(id)?,
        None => Json::Null,
    };
    let app = match &n.app {
        Some(app) => to_json(&app.to_value())?,
        None => Json::Null,
    };
    Ok(json!({
        "route": n.route,
        "address": n.address,
        "identity": identity,
        "error": n.error,
        "app": app,
    }))
}

fn text_encoding(name: &str) -> Result<TextEncoding> {
    match name {
        "utf-8" | "utf8" => Ok(TextEncoding::Utf8),
        "ascii" => Ok(TextEncoding::Ascii),
        "latin-1" | "latin1" | "iso8859-1" | "iso-8859-1" => Ok(TextEncoding::Latin1),
        "cp1252" | "windows-1252" => Ok(TextEncoding::Cp1252),
        other => Err(invalid(format!(
            "unsupported description encoding {other:?} (utf-8, ascii, latin-1 or cp1252)"
        ))),
    }
}

fn unit(unit: Option<u32>) -> Result<Option<u8>> {
    unit.map(|u| u8::try_from(u).map_err(|_| invalid(format!("unit {u} is not 0 to 255"))))
        .transpose()
}

fn seconds(value: f64, what: &str) -> Result<Duration> {
    Duration::try_from_secs_f64(value)
        .ok()
        .filter(|d| !d.is_zero())
        .ok_or_else(|| invalid(format!("{what} must be a positive number of seconds")))
}

// ------------------------------------------------------------------------------------------------ the class

/// A CIP generic message (explicit messaging), as pycomm3's `generic_message`.
#[napi(object, js_name = "GenericMessage")]
pub struct MessageJs {
    /// The service code, such as 0x0E (Get Attribute Single).
    pub service: u32,
    /// The class code.
    pub class_code: u32,
    /// The instance (0 for the class attributes).
    pub instance: u32,
    /// The attribute, if any.
    pub attribute: Option<u32>,
    /// The request data.
    pub request_data: Option<Buffer>,
    /// Send over the CIP connection (Forward Open first if needed). Default true.
    pub connected: Option<bool>,
    /// Unconnected only: wrap the request in an Unconnected Send along `routePath`. Default false.
    pub unconnected_send: Option<bool>,
    /// The route of the Unconnected Send: absent for the driver's path, "" for none, else e.g. "bp/2".
    pub route_path: Option<String>,
    /// The name of the result. Default "generic".
    pub name: Option<String>,
}

/// One driver of any kind: Logix, SLC, plain CIP, Modbus, S7comm-plus, classic S7 or OPC UA. Calls the kind does
/// not support fail with kind `unsupported`.
#[napi]
pub struct NativeDriver {
    kind: Arc<Kind>,
    /// How many times `close` was called: a subscription made before a close ends with it.
    closes: Arc<AtomicU64>,
}

type ConnectionFn = ThreadsafeFunction<Json, (), Json, Status, false, true>;
type DeliverFn = ThreadsafeFunction<Json, (), Json, Status, false>;
/// A batch of changes, a failed subscribe (the tagged error message), then null at the end.
type Delivery = Option<Either<JsChanges, String>>;
/// A queue of one, called Blocking: while JavaScript is behind, the thread waits instead of draining the core
/// subscription, which then keeps the latest value per tag and counts the replaced ones in `dropped`.
type ChangesFn = ThreadsafeFunction<Delivery, (), Delivery, Status, false, false, 1>;

#[napi]
impl NativeDriver {
    /// Makes a driver of `kind` ("logix", "slc", "cip", "modbus", "s7plus", "s7" or "opcua") for `path`; it
    /// connects on `open`. `options` is the JSON shape of the kind's options and the session options.
    #[napi(constructor)]
    pub fn new(kind: String, path: String, options: Option<Json>) -> Result<Self> {
        let o = match options {
            None | Some(Json::Null) => Map::new(),
            Some(Json::Object(m)) => m,
            Some(_) => return Err(invalid("options must be an object")),
        };
        Ok(NativeDriver {
            kind: Arc::new(make(&kind, &path, &o)?),
            closes: Arc::default(),
        })
    }

    /// Runs `f` with the driver on the blocking thread pool.
    fn run<'e, T, F>(&self, env: &'e Env, f: F) -> Result<PromiseRaw<'e, T>>
    where
        T: napi::bindgen_prelude::ToNapiValue + Send + 'static,
        F: FnOnce(&Kind) -> Result<T> + Send + 'static,
    {
        let kind = Arc::clone(&self.kind);
        blocking(env, move || f(&kind))
    }

    /// Opens the link and runs the protocol's setup. A refused session is a comm error.
    #[napi(ts_return_type = "Promise<void>")]
    pub fn open<'e>(&self, env: &'e Env) -> Result<PromiseRaw<'e, ()>> {
        self.run(env, |k| {
            let ok = match k {
                Kind::Cip(d) => d.open(),
                k => k.session("open")?.open(),
            }
            .map_err(core_err)?;
            if ok {
                Ok(())
            } else {
                Err(core_err(Error::comm(
                    CommKind::Refused,
                    "the target refused the session",
                )))
            }
        })
    }

    /// Closes the link; queued requests fail, subscriptions end, reconnecting stops.
    #[napi(ts_return_type = "Promise<void>")]
    pub fn close<'e>(&self, env: &'e Env) -> Result<PromiseRaw<'e, ()>> {
        self.closes.fetch_add(1, Ordering::SeqCst);
        self.run(env, |k| {
            match k {
                Kind::Cip(d) => d.close(),
                k => k.session("close")?.close(),
            }
            .map_err(core_err)
        })
    }

    /// True while the link is up. No I/O.
    #[napi(getter)]
    pub fn connected(&self) -> bool {
        match self.kind.as_ref() {
            Kind::Cip(d) => d.connected(),
            k => k.session("connected").is_ok_and(|d| d.connected()),
        }
    }

    /// "closed", "connected" or "reconnecting". No I/O.
    #[napi(getter)]
    pub fn connection_state(&self) -> Result<Json> {
        match self.kind.as_ref() {
            Kind::Cip(d) => Ok(json!(if d.connected() { "connected" } else { "closed" })),
            k => to_json(&k.session("connectionState")?.connection_state()),
        }
    }

    /// The session diagnostics (`SessionStats` JSON shape). No I/O.
    #[napi]
    pub fn stats(&self) -> Result<Json> {
        to_json(&self.kind.session("stats")?.stats())
    }

    /// Zeroes the counters of `stats`.
    #[napi]
    pub fn reset_stats(&self) -> Result<()> {
        self.kind.session("resetStats")?.reset_stats();
        Ok(())
    }

    /// Calls `callback` with each connection event (`ConnectionEvent` JSON shape), on the JavaScript thread. The
    /// callback is weak: it does not keep the process alive.
    #[napi(ts_args_type = "callback: (event: any) => void")]
    pub fn on_connection(&self, callback: ConnectionFn) -> Result<()> {
        let d = self.kind.session("connection events")?;
        d.set_connection_callback(Some(Box::new(move |event| {
            if let Ok(j) = serde_json::to_value(event) {
                callback.call(j, ThreadsafeFunctionCallMode::NonBlocking);
            }
        })));
        Ok(())
    }

    /// Queues a read; reads queued together are sent as one where the protocol allows it.
    #[napi(ts_return_type = "Promise<Array<Tag>>")]
    pub fn read<'e>(
        &self,
        env: &'e Env,
        tags: Vec<String>,
        token: Option<&CancelToken>,
    ) -> Result<PromiseRaw<'e, Vec<JsTag>>> {
        let names: Vec<&str> = tags.iter().map(String::as_str).collect();
        let handle = self.kind.session("read")?.read_async(&names);
        if let Some(t) = token {
            t.add(handle.canceller());
        }
        env.spawn_future(async move { handle.await.map(crate::value::tags).map_err(core_err) })
    }

    /// Queues a write of `values[i]` to `tags[i]`; writes run in queue order and are never sent twice.
    #[napi(ts_return_type = "Promise<Array<Tag>>")]
    pub fn write<'e>(
        &self,
        env: &'e Env,
        tags: Vec<String>,
        values: Vec<In>,
        token: Option<&CancelToken>,
    ) -> Result<PromiseRaw<'e, Vec<JsTag>>> {
        if tags.len() != values.len() {
            return Err(invalid("one value per tag"));
        }
        let unsafe_input: Vec<bool> = values
            .iter()
            .map(|v| crate::value::has_unsafe_integer(&v.0))
            .collect();
        let from_numbers: Vec<bool> = values.iter().map(|v| !v.1).collect();
        let items: Vec<(&str, Value)> = tags
            .iter()
            .map(String::as_str)
            .zip(values.into_iter().map(|v| v.0))
            .collect();
        let handle = self.kind.session("write")?.write_async(&items);
        if let Some(t) = token {
            t.add(handle.canceller());
        }
        env.spawn_future(async move {
            let mut results = handle.await.map_err(core_err)?;
            crate::value::hint_bigint(&mut results, &unsafe_input);
            crate::value::echo_numbers(&mut results, &from_numbers);
            Ok(crate::value::tags(results))
        })
    }

    /// Subscribes to `tags`, polled every `interval` seconds: `callback` gets each batch of changes on the JavaScript
    /// thread, then null once the subscription ends (closed, or the driver closed). If the subscribe itself fails
    /// (it runs off the JavaScript thread: OPC UA creates the subscription on the server), `callback` gets the tagged
    /// error message before the null. The callback keeps the process alive until then.
    #[napi(
        ts_args_type = "tags: Array<string>, interval: number, deadband: number | undefined | null,                            callback: (changes: Changes | string | null) => void"
    )]
    pub fn subscribe(
        &self,
        tags: Vec<String>,
        interval: f64,
        deadband: Option<f64>,
        callback: ChangesFn,
    ) -> Result<NativeSubscription> {
        self.kind.session("subscribe")?;
        if tags.is_empty() {
            return Err(invalid("a subscription needs at least one tag"));
        }
        let options = SubscribeOptions {
            interval: seconds(interval, "interval")?,
            deadband,
        };
        let state = Arc::new(SubState::default());
        let shared = Arc::clone(&state);
        let kind = Arc::clone(&self.kind);
        let closes = Arc::clone(&self.closes);
        let closes_before = closes.load(Ordering::SeqCst);
        std::thread::Builder::new()
            .name("ciplink-node-subscription".into())
            .spawn(move || {
                let names: Vec<&str> = tags.iter().map(String::as_str).collect();
                let made = kind
                    .session("subscribe")
                    .and_then(|d| d.subscribe(&names, options).map_err(core_err));
                drop(kind); // the subscription must not keep its driver alive
                // a close called after this subscribe (on the JavaScript thread) ends it, as if it had run first
                let closed_since = closes.load(Ordering::SeqCst) != closes_before;
                match made {
                    Ok(sub) => {
                        let sub = Arc::new(sub);
                        *shared.sub.lock().unwrap_or_else(PoisonError::into_inner) =
                            Some(Arc::clone(&sub));
                        if closed_since || shared.closed.load(Ordering::SeqCst) {
                            sub.close();
                        }
                        while let Some(changes) = sub.recv() {
                            callback.call(
                                Some(Either::A(JsChanges(changes))),
                                ThreadsafeFunctionCallMode::Blocking,
                            );
                        }
                    }
                    Err(e) if !closed_since => {
                        callback.call(
                            Some(Either::B(e.reason)),
                            ThreadsafeFunctionCallMode::Blocking,
                        );
                    }
                    Err(_) => {}
                }
                shared.closed.store(true, Ordering::SeqCst);
                callback.call(None, ThreadsafeFunctionCallMode::Blocking);
            })
            .map_err(internal)?;
        Ok(NativeSubscription { state })
    }

    // -------------------------------------------------------------------------------------------- CIP

    /// The connection size of the next Forward Open (CIP kinds). No I/O.
    #[napi]
    pub fn connection_size(&self) -> Result<u32> {
        cip!(self.kind.as_ref(), "connectionSize", |d| Ok(d
            .connection_size()
            .into()))
    }

    /// Sets the connection size of the next Forward Open (1 to 65535).
    #[napi(ts_return_type = "Promise<void>")]
    pub fn set_connection_size<'e>(&self, env: &'e Env, size: u32) -> Result<PromiseRaw<'e, ()>> {
        let size = u16::try_from(size)
            .ok()
            .filter(|s| *s > 0)
            .ok_or_else(|| invalid("the connection size must be 1 to 65535"))?;
        self.run(env, move |k| {
            cip!(k, "setConnectionSize", |d| d
                .set_connection_size(size)
                .map_err(core_err))
        })
    }

    /// The socket timeout in seconds, null if it blocks forever. No I/O.
    #[napi]
    pub fn socket_timeout(&self) -> Result<Option<f64>> {
        let t = match self.kind.as_ref() {
            Kind::Logix(d) => d.socket_timeout(),
            Kind::Slc(d) => d.socket_timeout(),
            Kind::Cip(d) => d.socket_timeout(),
            Kind::Modbus(d) => Some(d.socket_timeout()),
            Kind::S7Plus(d) => d.socket_timeout(),
            Kind::S7(d) => Some(d.socket_timeout()),
            Kind::OpcUa(_) => return Err(unsupported("socketTimeout")),
        };
        Ok(t.map(|t| t.as_secs_f64()))
    }

    /// Sets the socket timeout in seconds (null blocks forever, CIP and S7comm-plus only); applies at once.
    #[napi(ts_return_type = "Promise<void>")]
    pub fn set_socket_timeout<'e>(
        &self,
        env: &'e Env,
        seconds_or_null: Option<f64>,
    ) -> Result<PromiseRaw<'e, ()>> {
        let timeout = seconds_or_null
            .map(|s| seconds(s, "the socket timeout"))
            .transpose()?;
        self.run(env, move |k| {
            let forever = || invalid("this driver cannot block forever: give a timeout");
            match k {
                Kind::Logix(d) => d.set_socket_timeout(timeout),
                Kind::Slc(d) => d.set_socket_timeout(timeout),
                Kind::Cip(d) => d.set_socket_timeout(timeout),
                Kind::S7Plus(d) => d.set_socket_timeout(timeout),
                Kind::Modbus(d) => d.set_socket_timeout(timeout.ok_or_else(forever)?),
                Kind::S7(d) => d.set_socket_timeout(timeout.ok_or_else(forever)?),
                Kind::OpcUa(_) => return Err(unsupported("setSocketTimeout")),
            }
            .map_err(core_err)
        })
    }

    /// Sends a CIP generic message; the result's value is the reply data (a Buffer) or null.
    #[napi(ts_return_type = "Promise<Tag>")]
    pub fn generic_message<'e>(
        &self,
        env: &'e Env,
        message: MessageJs,
    ) -> Result<PromiseRaw<'e, JsTag>> {
        let service = u8::try_from(message.service)
            .map_err(|_| invalid("the service code must be 0 to 255"))?;
        let msg = CoreMessage {
            service,
            class_code: LogicalValue::Int(message.class_code.into()),
            instance: LogicalValue::Int(message.instance.into()),
            attribute: message.attribute.map(LogicalValue::from),
            request_data: message.request_data.map(|b| b.to_vec()).unwrap_or_default(),
            name: message.name.unwrap_or_else(|| "generic".into()),
            connected: message.connected.unwrap_or(true),
            unconnected_send: message.unconnected_send.unwrap_or(false),
            route_path: match message.route_path {
                None => RoutePath::Current,
                Some(r) if r.is_empty() => RoutePath::None,
                Some(r) => RoutePath::Text(r),
            },
        };
        self.run(env, move |k| {
            cip!(k, "genericMessage", |d| d
                .generic_message(&msg)
                .map(|r| JsTag(r.tag))
                .map_err(core_err))
        })
    }

    /// Sends a raw connected CIP message (without the sequence count) and returns the raw reply frame.
    #[napi(ts_return_type = "Promise<Buffer>")]
    pub fn send_connected<'e>(
        &self,
        env: &'e Env,
        message: Buffer,
    ) -> Result<PromiseRaw<'e, Buffer>> {
        let message = message.to_vec();
        self.run(env, move |k| {
            cip!(k, "sendConnected", |d| d
                .send_connected_raw(&message)
                .map(Buffer::from)
                .map_err(core_err))
        })
    }

    /// Sends a raw unconnected CIP message (SendRRData) and returns the raw reply frame.
    #[napi(ts_return_type = "Promise<Buffer>")]
    pub fn send_unconnected<'e>(
        &self,
        env: &'e Env,
        message: Buffer,
    ) -> Result<PromiseRaw<'e, Buffer>> {
        let message = message.to_vec();
        self.run(env, move |k| {
            cip!(k, "sendUnconnected", |d| d
                .send_unconnected_raw(&message)
                .map(Buffer::from)
                .map_err(core_err))
        })
    }

    /// The identity of the module in backplane `slot`.
    #[napi(ts_return_type = "Promise<any>")]
    pub fn get_module_info<'e>(&self, env: &'e Env, slot: i64) -> Result<PromiseRaw<'e, Json>> {
        self.run(env, move |k| {
            cip!(k, "getModuleInfo", |d| to_json(
                &d.get_module_info(slot).map_err(core_err)?
            ))
        })
    }

    /// The identity of the device at `route` ("" for the driver's device).
    #[napi(ts_return_type = "Promise<any>")]
    pub fn get_identity<'e>(&self, env: &'e Env, route: String) -> Result<PromiseRaw<'e, Json>> {
        self.run(env, move |k| {
            cip!(k, "getIdentity", |d| to_json(
                &d.identity_at(&route).map_err(core_err)?
            ))
        })
    }

    /// What the ciplink device at `route` runs, null for any other device.
    #[napi(ts_return_type = "Promise<any>")]
    pub fn get_app<'e>(&self, env: &'e Env, route: String) -> Result<PromiseRaw<'e, Json>> {
        self.run(env, move |k| {
            cip!(k, "getApp", |d| match d.app_at(&route).map_err(core_err)? {
                Some(app) => to_json(&app.to_value()),
                None => Ok(Json::Null),
            })
        })
    }

    /// The ports of the device at `route`.
    #[napi(ts_return_type = "Promise<any>")]
    pub fn get_ports<'e>(&self, env: &'e Env, route: String) -> Result<PromiseRaw<'e, Json>> {
        self.run(env, move |k| {
            cip!(k, "getPorts", |d| Ok(Json::Array(
                d.ports_at(&route)
                    .map_err(core_err)?
                    .iter()
                    .map(port_json)
                    .collect()
            )))
        })
    }

    /// Probes every address on `port` of the device at `route` from `workers` connections; the nodes in address
    /// order.
    #[napi(ts_return_type = "Promise<any>")]
    pub fn browse_port<'e>(
        &self,
        env: &'e Env,
        route: String,
        port: u32,
        nodes: Option<Vec<String>>,
        workers: u32,
    ) -> Result<PromiseRaw<'e, Json>> {
        let port = u16::try_from(port).map_err(|_| invalid("the port must be 0 to 65535"))?;
        self.run(env, move |k| {
            cip!(k, "browsePort", |d| {
                let found = d
                    .browse_port(&route, port, nodes.as_deref(), workers.max(1) as usize)
                    .map_err(core_err)?;
                found
                    .iter()
                    .map(node_json)
                    .collect::<Result<Vec<_>>>()
                    .map(Json::Array)
            })
        })
    }

    /// [`browse_port`](Self::browse_port) delivering each node as it answers: `callback` gets `{node}` for each,
    /// then `{end: true, error}` (`error` a tagged message or null). Cancelling `token` stops the scan.
    #[napi(
        ts_args_type = "route: string, port: number, nodes: Array<string> | undefined | null, workers: number, \
                           token: CancelToken, callback: (item: any) => void"
    )]
    pub fn scan_port(
        &self,
        route: String,
        port: u32,
        nodes: Option<Vec<String>>,
        workers: u32,
        token: &CancelToken,
        callback: DeliverFn,
    ) -> Result<()> {
        let port = u16::try_from(port).map_err(|_| invalid("the port must be 0 to 65535"))?;
        cip!(self.kind.as_ref(), "scanPort", |_d| Ok(()))?;
        let kind = Arc::clone(&self.kind);
        let stop = token.flag();
        std::thread::Builder::new()
            .name("ciplink-node-scan".into())
            .spawn(move || {
                let mut found = |node: Node| {
                    if let Ok(j) = node_json(&node) {
                        callback.call(
                            json!({ "node": j }),
                            ThreadsafeFunctionCallMode::NonBlocking,
                        );
                    }
                    !stop.is_cancelled()
                };
                let workers = workers.max(1) as usize;
                let result: Result<()> = cip!(kind.as_ref(), "scanPort", |d| d
                    .scan_port(&route, port, nodes.as_deref(), workers, &mut found)
                    .map_err(core_err));
                let error = result.err().map(|e| e.reason);
                callback.call(
                    json!({ "end": true, "error": error }),
                    ThreadsafeFunctionCallMode::NonBlocking,
                );
            })
            .map_err(internal)?;
        Ok(())
    }

    // -------------------------------------------------------------------------------------------- tag model

    /// The uploaded tag definitions (Logix) or top-level tags (S7comm-plus), by name. No I/O.
    #[napi(ts_return_type = "any")]
    pub fn tags(&self) -> Result<Json> {
        match self.kind.as_ref() {
            Kind::Logix(d) => {
                let defs = d.definitions();
                to_json(&WithProbes::new(&defs.tags, &defs.probes))
            }
            Kind::S7Plus(d) => to_json(&d.tags()),
            Kind::Modbus(d) => to_json(&d.map().tags().collect::<Vec<_>>()),
            _ => Err(unsupported("tags")),
        }
    }

    /// The structure data types by name (Logix, S7comm-plus). No I/O.
    #[napi(ts_return_type = "any")]
    pub fn data_types(&self) -> Result<Json> {
        match self.kind.as_ref() {
            Kind::Logix(d) => {
                let defs = d.definitions();
                to_json(&WithProbes::new(&defs.data_types, &defs.probes))
            }
            Kind::S7Plus(d) => to_json(&d.data_types()),
            _ => Err(unsupported("dataTypes")),
        }
    }

    /// The controller information read on open (Logix). No I/O.
    #[napi(ts_return_type = "any")]
    pub fn info(&self) -> Result<Json> {
        to_json(&self.kind.logix("info")?.info())
    }

    /// Uploads the tag list (Logix: `program` null for controller tags, "*" for all; S7comm-plus: the flat
    /// symbol list, the arguments ignored).
    #[napi(ts_return_type = "Promise<any>")]
    pub fn tag_list<'e>(
        &self,
        env: &'e Env,
        program: Option<String>,
        cache: bool,
        filter: String,
    ) -> Result<PromiseRaw<'e, Json>> {
        self.run(env, move |k| match k {
            Kind::S7Plus(d) => to_json(&d.tag_list().map_err(core_err)?),
            k => {
                let d = k.logix("tagList")?;
                let list = d
                    .get_tag_list(program.as_deref(), cache, &filter)
                    .map_err(core_err)?;
                to_json(&WithProbes::new(&list[..], &d.aoi_probes()))
            }
        })
    }

    /// The definition of a tag or member (Logix), or one symbol (S7comm-plus).
    #[napi(ts_return_type = "Promise<any>")]
    pub fn tag_info<'e>(&self, env: &'e Env, name: String) -> Result<PromiseRaw<'e, Json>> {
        self.run(env, move |k| match k {
            Kind::S7Plus(d) => to_json(&d.get_tag_info(&name).map_err(core_err)?),
            k => {
                let d = k.logix("tagInfo")?;
                let info = d.get_tag_info(&name).map_err(core_err)?;
                to_json(&WithProbes::new(&info, &d.aoi_probes()))
            }
        })
    }

    /// The controller (Logix: identity and keyswitch; S7comm-plus and classic S7: CPU information).
    #[napi(ts_return_type = "Promise<any>")]
    pub fn get_plc_info<'e>(&self, env: &'e Env) -> Result<PromiseRaw<'e, Json>> {
        self.run(env, |k| match k {
            Kind::S7Plus(d) => to_json(&d.get_plc_info().map_err(core_err)?),
            Kind::S7(d) => to_json(&d.cpu_info().map_err(core_err)?),
            k => to_json(&k.logix("getPlcInfo")?.get_plc_info().map_err(core_err)?),
        })
    }

    /// The controller's program name (Logix) or CPU name (S7comm-plus; null if none).
    #[napi(ts_return_type = "Promise<string | null>")]
    pub fn get_plc_name<'e>(&self, env: &'e Env) -> Result<PromiseRaw<'e, Option<String>>> {
        self.run(env, |k| match k {
            Kind::S7Plus(d) => match d.name() {
                Some(n) => Ok(Some(n)),
                None => Ok(d.get_plc_info().map_err(core_err)?.name),
            },
            k => k
                .logix("getPlcName")?
                .get_plc_name()
                .map(Some)
                .map_err(core_err),
        })
    }

    // -------------------------------------------------------------------------------------------- Logix

    /// Reads the PLC clock; the value is `{microseconds}` since 1970 UTC.
    #[napi(ts_return_type = "Promise<Tag>")]
    pub fn get_plc_time<'e>(&self, env: &'e Env) -> Result<PromiseRaw<'e, JsTag>> {
        self.run(env, |k| {
            k.logix("getPlcTime")?
                .get_plc_time()
                .map(JsTag)
                .map_err(core_err)
        })
    }

    /// Sets the PLC clock to `microseconds` since 1970 UTC, or to this computer's clock.
    #[napi(ts_return_type = "Promise<Tag>")]
    pub fn set_plc_time<'e>(
        &self,
        env: &'e Env,
        microseconds: Option<f64>,
    ) -> Result<PromiseRaw<'e, JsTag>> {
        let us = match microseconds {
            None => None,
            Some(us) if us.is_finite() && us >= 0.0 => Some(us as u64),
            Some(_) => return Err(invalid("the PLC clock starts in 1970")),
        };
        self.run(env, move |k| {
            k.logix("setPlcTime")?
                .set_plc_time(us)
                .map(JsTag)
                .map_err(core_err)
        })
    }

    /// Reloads the tag list if the controller's tag table changed; true if it did.
    #[napi(ts_return_type = "Promise<boolean>")]
    pub fn check_tag_table<'e>(&self, env: &'e Env) -> Result<PromiseRaw<'e, bool>> {
        self.run(env, |k| {
            k.logix("checkTagTable")?
                .check_tag_table()
                .map_err(core_err)
        })
    }

    /// The tag table version the tags were loaded at (5 numbers), or null. No I/O.
    #[napi(ts_return_type = "Array<number> | null")]
    pub fn tag_table_version(&self) -> Result<Json> {
        Ok(
            match self.kind.logix("tagTableVersion")?.tag_table_version() {
                None => Json::Null,
                Some((a, b, c, d, e)) => json!([a, b, c, d, e]),
            },
        )
    }

    /// Reads tags, a structure whole instead of its members when that is cheaper; `together` structures always in
    /// one reply.
    #[napi(ts_return_type = "Promise<Array<Tag>>")]
    pub fn read_planned<'e>(
        &self,
        env: &'e Env,
        tags: Vec<String>,
        together: Vec<String>,
    ) -> Result<PromiseRaw<'e, Vec<JsTag>>> {
        self.run(env, move |k| {
            let names: Vec<&str> = tags.iter().map(String::as_str).collect();
            let together: Vec<&str> = together.iter().map(String::as_str).collect();
            k.logix("readPlanned")?
                .read_planned(&names, &together)
                .map(crate::value::tags)
                .map_err(core_err)
        })
    }

    /// Reads the Descriptions of tags (0x7F is the project's default language).
    #[napi(ts_return_type = "Promise<Array<Tag>>")]
    pub fn get_tag_descriptions<'e>(
        &self,
        env: &'e Env,
        tags: Vec<String>,
        language: u32,
        encoding: String,
    ) -> Result<PromiseRaw<'e, Vec<JsTag>>> {
        let language =
            u16::try_from(language).map_err(|_| invalid("the language must be 0 to 65535"))?;
        let encoding = text_encoding(&encoding)?;
        self.run(env, move |k| {
            let names: Vec<&str> = tags.iter().map(String::as_str).collect();
            k.logix("getTagDescriptions")?
                .get_tag_descriptions(&names, language, encoding)
                .map(crate::value::tags)
                .map_err(core_err)
        })
    }

    /// Authenticates this connection for Description reads: with the bundled credentials, or with a certificate
    /// and its DER private key. The value is true on success.
    #[napi(ts_return_type = "Promise<Tag>")]
    pub fn authenticate_metadata<'e>(
        &self,
        env: &'e Env,
        certificate: Option<Buffer>,
        private_key_der: Option<Buffer>,
    ) -> Result<PromiseRaw<'e, JsTag>> {
        let credentials = match (certificate, private_key_der) {
            (None, None) => None,
            (Some(cert), Some(key)) => {
                Some(LogixMetadataCredentials::new(&cert, &key).map_err(core_err)?)
            }
            _ => {
                return Err(invalid(
                    "pass both the certificate and the private key, or neither for the bundled credentials",
                ));
            }
        };
        self.run(env, move |k| {
            Ok(JsTag(
                k.logix("authenticateMetadata")?
                    .authenticate_metadata(credentials.as_ref()),
            ))
        })
    }

    /// Starts a controller-side trend of `tags` (`TrendOptions` JSON shape).
    #[napi(ts_return_type = "Promise<NativeTrend>")]
    pub fn trend<'e>(
        &self,
        env: &'e Env,
        tags: Vec<String>,
        options: Option<Json>,
    ) -> Result<PromiseRaw<'e, NativeTrend>> {
        let options: TrendOptions = match options {
            None | Some(Json::Null) => TrendOptions::default(),
            Some(Json::Object(o)) => parse(&o)?,
            Some(_) => return Err(invalid("options must be an object")),
        };
        self.run(env, move |k| {
            let names: Vec<&str> = tags.iter().map(String::as_str).collect();
            k.logix("trend")?
                .trend(&names, options)
                .map(NativeTrend::new)
                .map_err(core_err)
        })
    }

    // -------------------------------------------------------------------------------------------- SLC

    /// The processor type, e.g. "1747-L552", or null.
    #[napi(ts_return_type = "Promise<string | null>")]
    pub fn processor_type<'e>(&self, env: &'e Env) -> Result<PromiseRaw<'e, Option<String>>> {
        self.run(env, |k| {
            k.slc("processorType")?
                .get_processor_type()
                .map_err(core_err)
        })
    }

    /// The data file directory: `{"N7": {elements, length}, ...}`.
    #[napi(ts_return_type = "Promise<any>")]
    pub fn file_directory<'e>(&self, env: &'e Env) -> Result<PromiseRaw<'e, Json>> {
        self.run(env, |k| {
            let files = k
                .slc("fileDirectory")?
                .get_file_directory()
                .map_err(core_err)?;
            Ok(Json::Object(
                files
                    .into_iter()
                    .map(|(name, f)| (name, json!({"elements": f.elements, "length": f.length})))
                    .collect(),
            ))
        })
    }

    /// Reads `count` records of data log queue `queue` (null where none was read).
    #[napi(ts_return_type = "Promise<Array<any>>")]
    pub fn datalog_queue<'e>(
        &self,
        env: &'e Env,
        count: u32,
        queue: u32,
    ) -> Result<PromiseRaw<'e, Json>> {
        let queue = u8::try_from(queue).map_err(|_| invalid("the queue must be 0 to 255"))?;
        self.run(env, move |k| {
            let logs = k
                .slc("datalogQueue")?
                .get_datalog_queue(count as usize, queue)
                .map_err(core_err)?;
            to_json(&logs)
        })
    }

    // -------------------------------------------------------------------------------------------- Modbus

    /// Device Identification (FC43 / MEI 14) of `unit` (absent: the path's unit).
    #[napi(ts_return_type = "Promise<any>")]
    pub fn device_info<'e>(
        &self,
        env: &'e Env,
        unit_number: Option<u32>,
    ) -> Result<PromiseRaw<'e, Json>> {
        let unit_number = unit(unit_number)?;
        self.run(env, move |k| {
            to_json(
                &k.modbus("deviceInfo")?
                    .device_info(unit_number)
                    .map_err(core_err)?,
            )
        })
    }

    /// Sends one raw PDU (function code and data) and returns the reply PDU.
    #[napi(ts_return_type = "Promise<Buffer>")]
    pub fn send_pdu<'e>(
        &self,
        env: &'e Env,
        pdu: Buffer,
        unit_number: Option<u32>,
    ) -> Result<PromiseRaw<'e, Buffer>> {
        let unit_number = unit(unit_number)?;
        let pdu = pdu.to_vec();
        if pdu.is_empty() {
            return Err(invalid("the PDU is empty"));
        }
        self.run(env, move |k| {
            k.modbus("sendPdu")?
                .send_pdu(unit_number, &pdu)
                .map(Buffer::from)
                .map_err(core_err)
        })
    }

    // -------------------------------------------------------------------------------------------- S7

    /// The PDU size negotiated (classic S7), 0 before the first open. No I/O.
    #[napi]
    pub fn pdu_size(&self) -> Result<u32> {
        match self.kind.as_ref() {
            Kind::S7(d) => Ok(d.pdu_size().unwrap_or(0).into()),
            _ => Err(unsupported("pduSize")),
        }
    }

    /// The SHA-256 fingerprint of the certificate of the latest TLS handshake (S7comm-plus), or null. No I/O.
    #[napi]
    pub fn certificate_fingerprint(&self) -> Result<Option<String>> {
        Ok(self
            .kind
            .s7plus("certificateFingerprint")?
            .certificate_fingerprint())
    }

    /// Browses the symbol table again (S7comm-plus); true if the tags or types changed.
    #[napi(ts_return_type = "Promise<boolean>")]
    pub fn refresh_tags<'e>(&self, env: &'e Env) -> Result<PromiseRaw<'e, bool>> {
        self.run(env, |k| {
            k.s7plus("refreshTags")?.refresh_tags().map_err(core_err)
        })
    }

    /// The number of browses whose result differed (S7comm-plus). No I/O.
    #[napi]
    pub fn tags_version(&self) -> Result<f64> {
        Ok(self.kind.s7plus("tagsVersion")?.tags_version() as f64)
    }

    // -------------------------------------------------------------------------------------------- OPC UA

    /// The children of `node` (OPC UA).
    #[napi(ts_return_type = "Promise<any>")]
    pub fn browse<'e>(&self, env: &'e Env, node: String) -> Result<PromiseRaw<'e, Json>> {
        self.run(env, move |k| match k {
            Kind::OpcUa(d) => to_json(&d.browse(&node).map_err(core_err)?),
            _ => Err(unsupported("browse")),
        })
    }
}

/// Asks one device for its identity without a session; null when it does not answer.
#[napi(ts_return_type = "Promise<any>")]
pub fn list_identity(env: &Env, path: String) -> Result<PromiseRaw<'_, Json>> {
    blocking(env, move || {
        to_json(&CipDriver::list_identity(&path).map_err(core_err)?)
    })
}

/// Broadcasts List Identity (UDP) and returns every device that answers.
#[napi(ts_return_type = "Promise<any>")]
pub fn discover(env: &Env, broadcast: Option<String>) -> Result<PromiseRaw<'_, Json>> {
    blocking(env, move || {
        to_json(&CipDriver::discover(
            broadcast.as_deref().unwrap_or("255.255.255.255"),
        ))
    })
}

/// A running subscription of a [`NativeDriver`].
#[napi]
pub struct NativeSubscription {
    state: Arc<SubState>,
}

/// A subscription's core handle, once its thread has made it, and whether it was closed.
#[derive(Default)]
struct SubState {
    sub: Mutex<Option<Arc<Subscription>>>,
    closed: AtomicBool,
}

#[napi]
impl NativeSubscription {
    /// Unsubscribes: the callback gets null after the changes already delivered.
    #[napi]
    pub fn close(&self) {
        self.state.closed.store(true, Ordering::SeqCst);
        let sub = self
            .state
            .sub
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(sub) = sub.as_ref() {
            sub.close();
        }
    }

    /// True once unsubscribed, or the driver was closed.
    #[napi(getter)]
    pub fn closed(&self) -> bool {
        self.state.closed.load(Ordering::SeqCst)
            || self
                .state
                .sub
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
                .is_some_and(|s| s.is_closed())
    }
}
