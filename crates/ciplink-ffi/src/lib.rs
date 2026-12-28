//! C ABI over the ciplink Rust core, used by the C++ and C# bindings.
//!
//! # Design
//!
//! - One opaque handle type, [`CiplinkDriver`], made by [`ciplink_logix_new`], [`ciplink_slc_new`],
//!   [`ciplink_cip_new`], `ciplink_modbus_new`, [`ciplink_s7plus_new`] (Siemens S7-1500 / S7-1200),
//!   `ciplink_s7_new` (classic S7comm) or [`ciplink_opcua_new`] (any OPC UA server) and freed with
//!   [`ciplink_driver_free`]. Calls a driver kind does not support return [`CiplinkStatus::Unsupported`]. A handle
//!   can be used from several threads at once: every driver but plain CIP queues every call for its session thread, which does all of the driver's I/O, sends the reads queued together as one read, and
//!   reconnects in the background after a lost link (option `reconnect`).
//! - Async reads and writes ([`ciplink_read_async`], [`ciplink_write_async`]) take a completion callback and give
//!   a [`CiplinkRequest`] handle (poll, wait, free); [`ciplink_subscribe`] gives a [`CiplinkSubscription`];
//!   [`ciplink_set_connection_callback`] reports connection changes. Every callback runs on the driver's callback
//!   thread, one at a time, never on the caller's stack; a callback may call the library (the same driver
//!   included) but must not block for long or unwind.
//! - [`ciplink_set_log_callback`] passes the library's log (the hex dump of option `hex_dump` included) to a C
//!   callback; [`ciplink_abi_version`] is the ABI version, `CIPLINK_ABI_VERSION` in the header.
//! - A controller-side trend is a second handle type, [`CiplinkTrend`], made by [`ciplink_trend_start`] and freed
//!   with [`ciplink_trend_free`].
//! - A tag server is a third handle type, [`CiplinkServer`], made by [`ciplink_server_start`] and stopped and
//!   freed with [`ciplink_server_stop`].
//! - An adapter (ciplink as an I/O device a Logix controller owns) is a fourth, [`CiplinkAdapter`], made by
//!   `ciplink_adapter_start`, stopped by `ciplink_adapter_stop` and freed by `ciplink_adapter_free`.
//! - Every function returns a [`CiplinkStatus`]; 0 is success. The message of the latest failure is kept on the
//!   handle and on the calling thread: [`ciplink_last_error`] with the handle, or with NULL for the calling
//!   thread's latest failure (the one to use for constructors, handle-less calls, or a handle shared by threads).
//! - Values cross the ABI as UTF-8 JSON text. Every `char*` the library returns is owned by the caller and freed
//!   with [`ciplink_string_free`]; the raw reply frames of [`ciplink_send_connected`] and
//!   [`ciplink_send_unconnected`] are freed with [`ciplink_bytes_free`]. Nothing else is allocated by the
//!   library except handles.
//! - Per-tag failures are data in the result JSON, not a failed status.
//!
//! # Value JSON
//!
//! BOOL is `true`/`false`; integers are JSON numbers (full 64-bit range, signed and unsigned); REAL/LREAL are
//! numbers that always contain `.` or `e`; non-finite floats are `{"$float": "NaN" | "Infinity" | "-Infinity"}`;
//! strings are strings; raw bytes are `{"$bytes": "<lowercase hex>"}`; arrays are arrays; structures are
//! objects in member order. Writes accept the same forms (any number for a REAL, any integer for an integer
//! type, range checked by the driver).
//!
//! A tag result is `{"tag": str, "value": value|null, "type": str|null, "error": null|{"message": str,
//! "kind": str, "status": int|null, "ext": int|null, "comm": str|null}}`, `kind` being one of `not_found`,
//! `bad_value`, `bad_request`, `access`, `refused`, `table_changed`, `comm`, `device`, `other`, and `comm` the
//! kind of a communication failure when it is known: `connect`, `refused`, `dns`, `timeout`, `lost`,
//! `not_connected`, `reconnecting`, `closed`, `tls`, `protocol`, `queue_full`, `deadline`, `cancelled`, `internal`,
//! `other` (connection events carry it too). Every JSON shape is the serde shape of the core type
//! (`docs/dev/json-shapes.md`).
#![allow(unsafe_code)] // the C ABI needs raw pointers; every unsafe block says why it is sound
#![warn(missing_docs)]

use ciplink_core::browse::{Node, PortInfo};
use ciplink_core::cip::{CipDriver, CipOptions, GenericMessage, RoutePath, TagResult};
use ciplink_core::epath::LogicalValue;
use ciplink_core::logix::auth::LogixMetadataCredentials;
use ciplink_core::logix::driver::{LogixDriver, LogixOptions};
use ciplink_core::logix::metadata::TextEncoding;
use ciplink_core::logix::trend::{Trend, TrendOptions};
use ciplink_core::logix::types::WithProbes;
use ciplink_core::modbus::ModbusDriver;
use ciplink_core::opcua::OpcUaDriver;
use ciplink_core::prelude::*;
use ciplink_core::s7::S7Driver;
use ciplink_core::s7plus::S7PlusDriver;
use ciplink_core::slc::driver::SlcDriver;
use ciplink_core::transport::tcp_connector;
use ciplink_core::{CommKind, Error, ErrorKind, Value};
use serde_json::{Map, Value as Json};
use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_void};
use std::fmt::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::ptr;
use std::sync::Mutex;
use std::time::Duration;

// ------------------------------------------------------------------------------------------------ types

/// Status code returned by every function.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CiplinkStatus {
    /// Success.
    Ok = 0,
    /// Connection failure (Python `CommError`).
    Comm = 1,
    /// Encoding or decoding failure (Python `DataError`, `BufferEmptyError`).
    Data = 2,
    /// The reply could not be used (Python `ResponseError`).
    Response = 3,
    /// The request could not be built from the input (Python `RequestError`).
    Request = 4,
    /// A NULL pointer, bad UTF-8 or bad JSON was passed.
    InvalidArgument = 5,
    /// This driver kind does not support the call.
    Unsupported = 6,
    /// The library panicked (a bug); the handle stays usable.
    Panic = 7,
    /// [`ciplink_request_wait`] or [`ciplink_subscription_next`] timed out; the request carries on.
    Timeout = 8,
    /// The request was cancelled by [`ciplink_request_cancel`] before it was sent (comm kind `cancelled`).
    Cancelled = 9,
}

/// A driver handle: a Logix, SLC, plain CIP, Modbus, S7comm-plus, classic S7 or OPC UA driver.
pub struct CiplinkDriver {
    driver: Driver,
    last_error: Mutex<Option<String>>,
}

enum Driver {
    Logix(Box<LogixDriver>),
    Slc(SlcDriver),
    Cip(CipDriver),
    Modbus(Box<ModbusDriver>),
    S7Plus(Box<S7PlusDriver>),
    S7(Box<S7Driver>),
    OpcUa(Box<OpcUaDriver>),
}

impl Driver {
    /// The driver as a session driver; the plain CIP driver has none (`what` is the call, for the error).
    fn session(&self, what: &'static str) -> FfiResult<&dyn ciplink_core::Driver> {
        Ok(match self {
            Driver::Logix(d) => d.as_ref(),
            Driver::Slc(d) => d,
            Driver::Cip(_) => return Err(FfiError::Unsupported(what)),
            Driver::Modbus(d) => d.as_ref(),
            Driver::S7Plus(d) => d.as_ref(),
            Driver::S7(d) => d.as_ref(),
            Driver::OpcUa(d) => d.as_ref(),
        })
    }
}

/// A generic CIP message (like a Logix MSG instruction).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CiplinkMessage {
    /// Service code.
    pub service: u8,
    /// Class code.
    pub class_code: u32,
    /// Instance, 0 for the class attributes.
    pub instance: u32,
    /// Attribute, negative for none.
    pub attribute: i32,
    /// Request data (may be NULL when `request_data_len` is 0).
    pub request_data: *const u8,
    /// Length of `request_data`.
    pub request_data_len: usize,
    /// Send over the CIP connection (Forward Open first if needed), else unconnected.
    pub connected: bool,
    /// Unconnected only: wrap in an Unconnected Send along `route_path`.
    pub unconnected_send: bool,
    /// Route of the Unconnected Send: NULL for the driver's path, "" for none, else e.g. "bp/2".
    pub route_path: *const c_char,
    /// Name given to the result, NULL for "generic".
    pub name: *const c_char,
}

enum FfiError {
    Core(Error),
    Invalid(String),
    Unsupported(&'static str),
    /// A status and message as they are, e.g. a finished request's.
    Status(CiplinkStatus, String),
}

impl From<Error> for FfiError {
    fn from(e: Error) -> Self {
        FfiError::Core(e)
    }
}

type FfiResult<T> = Result<T, FfiError>;

thread_local! {
    static THREAD_ERROR: RefCell<Option<String>> = const { RefCell::new(None) };
}

fn status_of(err: &FfiError) -> (CiplinkStatus, String) {
    match err {
        FfiError::Core(e) => {
            let status = match e {
                Error::Comm {
                    kind: CommKind::Cancelled,
                    ..
                } => CiplinkStatus::Cancelled,
                Error::Comm { .. } => CiplinkStatus::Comm,
                Error::Data(_) | Error::BufferEmpty => CiplinkStatus::Data,
                Error::Response { .. } => CiplinkStatus::Response,
                Error::Request { .. } => CiplinkStatus::Request,
            };
            (status, e.message())
        }
        FfiError::Invalid(m) => (CiplinkStatus::InvalidArgument, m.clone()),
        FfiError::Unsupported(what) => (
            CiplinkStatus::Unsupported,
            format!("{what} is not supported by this driver"),
        ),
        FfiError::Status(status, m) => (*status, m.clone()),
    }
}

fn set_error(handle: Option<&CiplinkDriver>, message: String) {
    if let Some(h) = handle {
        *h.last_error.lock().unwrap_or_else(|p| p.into_inner()) = Some(message.clone());
    }
    THREAD_ERROR.with(|e| *e.borrow_mut() = Some(message));
}

/// Runs an entry point: catches panics, records the error, returns the status.
fn guard(handle: Option<&CiplinkDriver>, f: impl FnOnce() -> FfiResult<()>) -> CiplinkStatus {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(())) => CiplinkStatus::Ok,
        Ok(Err(e)) => {
            let (status, message) = status_of(&e);
            set_error(handle, message);
            status
        }
        Err(panic) => {
            let message = panic
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".into());
            set_error(handle, format!("internal error: {message}"));
            CiplinkStatus::Panic
        }
    }
}

/// Runs an entry point taking a handle; a NULL handle is an invalid argument.
fn with_handle(
    handle: *const CiplinkDriver,
    f: impl FnOnce(&CiplinkDriver) -> FfiResult<()>,
) -> CiplinkStatus {
    // SAFETY: the caller passes NULL or a live handle from a `ciplink_*_new` not yet freed.
    match unsafe { handle.as_ref() } {
        Some(h) => guard(Some(h), || f(h)),
        None => guard(None, || {
            Err(FfiError::Invalid("driver handle is NULL".into()))
        }),
    }
}

/// A required UTF-8 string argument.
fn arg_str<'a>(p: *const c_char, what: &str) -> FfiResult<&'a str> {
    if p.is_null() {
        return Err(FfiError::Invalid(format!("{what} is NULL")));
    }
    // SAFETY: not NULL, and the caller passes a NUL-terminated string that outlives the call.
    unsafe { CStr::from_ptr(p) }
        .to_str()
        .map_err(|_| FfiError::Invalid(format!("{what} is not valid UTF-8")))
}

/// An optional UTF-8 string argument (NULL is None).
fn opt_str<'a>(p: *const c_char, what: &str) -> FfiResult<Option<&'a str>> {
    if p.is_null() {
        Ok(None)
    } else {
        arg_str(p, what).map(Some)
    }
}

/// An optional byte buffer argument: NULL is None (its length must then be 0).
fn opt_bytes<'a>(p: *const u8, len: usize, what: &str) -> FfiResult<Option<&'a [u8]>> {
    if p.is_null() {
        return if len == 0 {
            Ok(None)
        } else {
            Err(FfiError::Invalid(format!("{what} is NULL")))
        };
    }
    // SAFETY: not NULL, and the caller passes `len` readable bytes that outlive the call.
    Ok(Some(unsafe { std::slice::from_raw_parts(p, len) }))
}

/// Writes `bytes` to a pair of out pointers as a library-owned buffer (NULL and 0 when empty).
fn put_bytes(out: *mut *mut u8, out_len: *mut usize, bytes: Vec<u8>) -> FfiResult<()> {
    if out.is_null() || out_len.is_null() {
        return Err(FfiError::Invalid("output pointer is NULL".into()));
    }
    let len = bytes.len();
    let data = if len == 0 {
        ptr::null_mut()
    } else {
        Box::into_raw(bytes.into_boxed_slice()).cast::<u8>()
    };
    // SAFETY: both checked not NULL; the caller passes writable locations.
    unsafe {
        *out = data;
        *out_len = len;
    }
    Ok(())
}

fn parse_json(text: &str, what: &str) -> FfiResult<Json> {
    serde_json::from_str(text)
        .map_err(|e| FfiError::Invalid(format!("{what} is not valid JSON: {e}")))
}

/// Writes `text` to an out pointer as a new C string.
fn put_string(out: *mut *mut c_char, text: String) -> FfiResult<()> {
    if out.is_null() {
        return Err(FfiError::Invalid("output pointer is NULL".into()));
    }
    let c =
        CString::new(text).map_err(|_| FfiError::Invalid("result contains a NUL byte".into()))?;
    // SAFETY: `out` is not NULL and the caller passes a writable `char*` location.
    unsafe { *out = c.into_raw() };
    Ok(())
}

fn check_out<T>(out: *mut *mut T) -> FfiResult<()> {
    if out.is_null() {
        return Err(FfiError::Invalid("output pointer is NULL".into()));
    }
    // SAFETY: not NULL; clear it so a failed call never leaves garbage for the caller to free.
    unsafe { *out = ptr::null_mut() };
    Ok(())
}

// ------------------------------------------------------------------------------------------------ JSON

/// JSON text of a core type (its serde shape, see `docs/dev/json-shapes.md`).
fn to_json(v: &impl serde::Serialize) -> String {
    // every type here serializes to JSON (string map keys only), so this never fails
    serde_json::to_string(v).unwrap_or_default()
}

/// A write value from JSON.
fn json_value(j: &Json) -> FfiResult<Value> {
    <Value as serde::Deserialize>::deserialize(j).map_err(|e| FfiError::Invalid(e.to_string()))
}

fn parse_hex(hex: &str) -> FfiResult<Vec<u8>> {
    let bad = || FfiError::Invalid(format!("bad $bytes hex {hex:?}"));
    if !hex.len().is_multiple_of(2) {
        return Err(bad());
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| {
            hex.get(i..i + 2)
                .and_then(|b| u8::from_str_radix(b, 16).ok())
                .ok_or_else(bad)
        })
        .collect()
}

// ------------------------------------------------------------------------------------------------ options

/// The session option keys every session driver takes (see [`session::session_options`]).
pub(crate) const SESSION_KEYS: &[&str] = &[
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

/// Refuses a key of `o` that is in none of `known`: a misspelt option, such as a certificate pin, would otherwise
/// be ignored without a word. `driver` names the driver in the message, which lists the keys it takes.
pub(crate) fn check_keys(o: &Map<String, Json>, driver: &str, known: &[&[&str]]) -> FfiResult<()> {
    match o
        .keys()
        .find(|k| !known.iter().any(|list| list.contains(&k.as_str())))
    {
        None => Ok(()),
        Some(key) => Err(FfiError::Invalid(format!(
            "unknown option {key:?} (the {driver} options are {})",
            known.concat().join(", ")
        ))),
    }
}

fn get_bool(o: &Map<String, Json>, key: &str, default: bool) -> FfiResult<bool> {
    match o.get(key) {
        None => Ok(default),
        Some(Json::Bool(b)) => Ok(*b),
        Some(_) => Err(FfiError::Invalid(format!("option {key} must be a boolean"))),
    }
}

fn cip_options(o: &Map<String, Json>, mut opts: CipOptions) -> FfiResult<CipOptions> {
    match o.get("socket_timeout") {
        None => {}
        Some(Json::Null) => opts.socket_timeout = None,
        Some(j) => {
            let secs = j
                .as_f64()
                .filter(|s| s.is_finite() && *s >= 0.0)
                .ok_or_else(|| {
                    FfiError::Invalid("option socket_timeout must be seconds or null".into())
                })?;
            opts.socket_timeout = Some(Duration::from_secs_f64(secs));
        }
    }
    if let Some(j) = o.get("connection_size") {
        opts.connection_size = j
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .ok_or_else(|| FfiError::Invalid("option connection_size must be 1 to 65535".into()))?;
    }
    Ok(opts)
}

fn options_map(p: *const c_char) -> FfiResult<Map<String, Json>> {
    match opt_str(p, "options")? {
        None => Ok(Map::new()),
        Some(t) if t.trim().is_empty() => Ok(Map::new()),
        Some(t) => match parse_json(t, "options")? {
            Json::Object(m) => Ok(m),
            _ => Err(FfiError::Invalid("options must be a JSON object".into())),
        },
    }
}

fn logix_options(o: &Map<String, Json>) -> FfiResult<LogixOptions> {
    let d = LogixOptions::default();
    let tag_namespace_filter = match o.get("tag_namespace_filter") {
        None | Some(Json::Null) => d.tag_namespace_filter,
        Some(Json::String(s)) => s.clone(),
        Some(_) => {
            return Err(FfiError::Invalid(
                "option tag_namespace_filter must be a string".into(),
            ));
        }
    };
    let tag_cache_file = match o.get("tag_cache_file") {
        None | Some(Json::Null) => None,
        Some(Json::String(s)) => Some(PathBuf::from(s)),
        Some(_) => {
            return Err(FfiError::Invalid(
                "option tag_cache_file must be a string".into(),
            ));
        }
    };
    Ok(LogixOptions {
        init_tags: get_bool(o, "init_tags", d.init_tags)?,
        init_program_tags: get_bool(o, "init_program_tags", d.init_program_tags)?,
        tag_namespace_filter,
        lazy_tags: get_bool(o, "lazy_tags", d.lazy_tags)?,
        tag_cache_file,
        cip: cip_options(o, d.cip)?,
    })
}

fn create(
    path: *const c_char,
    options: *const c_char,
    out: *mut *mut CiplinkDriver,
    make: impl FnOnce(&str, &Map<String, Json>) -> FfiResult<Driver>,
) -> CiplinkStatus {
    guard(None, || {
        check_out(out)?;
        let path = arg_str(path, "path")?;
        let opts = options_map(options)?;
        let driver = make(path, &opts)?;
        let handle = Box::new(CiplinkDriver {
            driver,
            last_error: Mutex::new(None),
        });
        // SAFETY: `out` was checked not NULL by check_out.
        unsafe { *out = Box::into_raw(handle) };
        Ok(())
    })
}

// ------------------------------------------------------------------------------------------------ handles

/// Creates a Logix driver (ControlLogix, CompactLogix, Micro800) for `path` (`ip`, `ip/slot` or a
/// CIP route, `ip:port` for a non-standard port). Not connected until [`ciplink_open`].
///
/// `options_json` may be NULL or `{}`; keys (all optional): `socket_timeout` (seconds, null to block forever, default
/// 5), `connection_size` (default 4000), `init_tags` (true), `init_program_tags` (true), `tag_namespace_filter` (""),
/// `lazy_tags` (false), `tag_cache_file` (null), `reconnect` (reconnect in the background after an open link is lost,
/// true), `reconnect_min` (seconds before the first attempt, doubled after each failed one, 0.1), `reconnect_max`
/// (longest wait between attempts, 10), `keep_alive` (seconds without traffic before a keep-alive request, null for
/// never, 30), `max_queue` (most requests waiting in the queue, 1 or more: one more fails at once with a Comm error,
/// null for no limit, the default), `request_deadline` (seconds a request may wait in the queue: one taken later fails
/// with a Comm error without being sent, null for no limit, the default), `hex_dump` (log every request and reply frame
/// as hex at debug level through the Rust `log` facade, false). A key the driver does not take is a
/// [`CiplinkStatus::InvalidArgument`] error naming it, here and in every `ciplink_*_new`, so a misspelt option is never
/// ignored.
///
/// # Safety
/// `path` and `options_json` are NULL or NUL-terminated strings; `out` is NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_logix_new(
    path: *const c_char,
    options_json: *const c_char,
    out: *mut *mut CiplinkDriver,
) -> CiplinkStatus {
    create(path, options_json, out, |path, o| {
        check_keys(o, "Logix", &[CIP_KEYS, LOGIX_KEYS, SESSION_KEYS])?;
        Ok(Driver::Logix(Box::new(LogixDriver::with_session(
            path,
            logix_options(o)?,
            session::session_options(o)?,
            tcp_connector(),
        )?)))
    })
}

/// Creates an SLC 500 / MicroLogix driver. Options: `socket_timeout` (default 5), `connection_size` (500), and
/// `reconnect`, `reconnect_min`, `reconnect_max`, `keep_alive`, `max_queue`, `request_deadline`, `hex_dump` as
/// [`ciplink_logix_new`].
///
/// # Safety
/// As [`ciplink_logix_new`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_slc_new(
    path: *const c_char,
    options_json: *const c_char,
    out: *mut *mut CiplinkDriver,
) -> CiplinkStatus {
    create(path, options_json, out, |path, o| {
        check_keys(o, "SLC", &[CIP_KEYS, SESSION_KEYS])?;
        let opts = cip_options(o, SlcDriver::default_options())?;
        let session = session::session_options(o)?;
        Ok(Driver::Slc(SlcDriver::with_session(
            path,
            opts,
            session,
            tcp_connector(),
        )?))
    })
}

/// Creates a plain CIP driver (generic messages only). Options: `socket_timeout` (default 5),
/// `connection_size` (4000); the session keys of [`ciplink_logix_new`] are accepted and have no effect.
///
/// # Safety
/// As [`ciplink_logix_new`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_cip_new(
    path: *const c_char,
    options_json: *const c_char,
    out: *mut *mut CiplinkDriver,
) -> CiplinkStatus {
    create(path, options_json, out, |path, o| {
        // the session keys too: the .NET and Java option classes share them, and this driver ignores them
        check_keys(o, "CIP", &[CIP_KEYS, SESSION_KEYS])?;
        let opts = cip_options(o, CipOptions::default())?;
        Ok(Driver::Cip(CipDriver::new(path, opts)?))
    })
}

/// Closes (errors ignored) and frees a driver. NULL is ignored. Pending requests fail (their `done` is called)
/// and subscriptions end; once it returns no callback of this driver runs again (unless it is called from one of
/// its callbacks: then the running callback finishes after it).
///
/// # Safety
/// `handle` is NULL or a handle from a `ciplink_*_new` not yet freed, and no other thread is using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_driver_free(handle: *mut CiplinkDriver) {
    if handle.is_null() {
        return;
    }
    let _ = catch_unwind(|| {
        // SAFETY: a live handle made by Box::into_raw in `create`, freed once (caller contract).
        let h = unsafe { Box::from_raw(handle) };
        let _ = match &h.driver {
            Driver::Logix(d) => d.close(),
            Driver::Slc(d) => d.close(),
            Driver::Cip(d) => d.close(),
            Driver::Modbus(d) => d.close(),
            Driver::S7Plus(d) => d.close(),
            Driver::S7(d) => d.close(),
            Driver::OpcUa(d) => d.close(),
        };
    });
}

/// Opens the connection (and, for Logix, reads the controller info and tag list). A refused session is a
/// [`CiplinkStatus::Comm`] error.
///
/// # Safety
/// `handle` is NULL or a live handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_open(handle: *const CiplinkDriver) -> CiplinkStatus {
    with_handle(handle, |h| {
        let ok = match &h.driver {
            Driver::Logix(d) => d.open()?,
            Driver::Slc(d) => d.open()?,
            Driver::Cip(d) => d.open()?,
            Driver::Modbus(d) => d.open()?,
            Driver::S7Plus(d) => d.open()?,
            Driver::S7(d) => d.open()?,
            Driver::OpcUa(d) => d.open()?,
        };
        if ok {
            Ok(())
        } else {
            Err(Error::comm(CommKind::Refused, "the target refused the session").into())
        }
    })
}

/// Closes the connection; the handle can be opened again. Requests still queued fail with a
/// [`CiplinkStatus::Comm`] error "driver closed" (their `done` is called), subscriptions end and reconnecting
/// stops; the request in flight finishes first.
///
/// # Safety
/// `handle` is NULL or a live handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_close(handle: *const CiplinkDriver) -> CiplinkStatus {
    with_handle(handle, |h| {
        match &h.driver {
            Driver::Logix(d) => d.close()?,
            Driver::Slc(d) => d.close()?,
            Driver::Cip(d) => d.close()?,
            Driver::Modbus(d) => d.close()?,
            Driver::S7Plus(d) => d.close()?,
            Driver::S7(d) => d.close()?,
            Driver::OpcUa(d) => d.close()?,
        }
        Ok(())
    })
}

/// True if the session is open; false for NULL.
///
/// # Safety
/// `handle` is NULL or a live handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_connected(handle: *const CiplinkDriver) -> bool {
    // SAFETY: NULL or a live handle (caller contract).
    let Some(h) = (unsafe { handle.as_ref() }) else {
        return false;
    };
    catch_unwind(AssertUnwindSafe(|| match &h.driver {
        Driver::Logix(d) => d.connected(),
        Driver::Slc(d) => d.connected(),
        Driver::Cip(d) => d.connected(),
        Driver::Modbus(d) => d.connected(),
        Driver::S7Plus(d) => d.connected(),
        Driver::S7(d) => d.connected(),
        Driver::OpcUa(d) => d.connected(),
    }))
    .unwrap_or(false)
}

// ------------------------------------------------------------------------------------------------ settings

/// The connection size used by the next Forward Open, in `*out_size`.
///
/// # Safety
/// `handle` is NULL or a live handle; `out_size` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_connection_size(
    handle: *const CiplinkDriver,
    out_size: *mut u16,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        if out_size.is_null() {
            return Err(FfiError::Invalid("output pointer is NULL".into()));
        }
        let size = match &h.driver {
            Driver::Logix(d) => d.connection_size(),
            Driver::Slc(d) => d.connection_size(),
            Driver::Cip(d) => d.connection_size(),
            Driver::Modbus(_) => return Err(FfiError::Unsupported("connection_size")),
            Driver::S7Plus(_) => return Err(FfiError::Unsupported("connection_size")),
            Driver::S7(_) => return Err(FfiError::Unsupported("connection_size")),
            Driver::OpcUa(_) => return Err(FfiError::Unsupported("connection_size")),
        };
        // SAFETY: not NULL and the caller passes a writable u16.
        unsafe { *out_size = size };
        Ok(())
    })
}

/// Sets the connection size (1 to 65535) used by the next Forward Open; sizes above 511 use a Large Forward
/// Open. 0 is an invalid argument; changing it while the CIP connection is open is a
/// [`CiplinkStatus::Request`] error (close first), as in the Python driver.
///
/// # Safety
/// `handle` is NULL or a live handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_set_connection_size(
    handle: *const CiplinkDriver,
    size: u16,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        if size == 0 {
            return Err(FfiError::Invalid(
                "connection_size must be an integer between 1 and 65535".into(),
            ));
        }
        match &h.driver {
            Driver::Logix(d) => d.set_connection_size(size)?,
            Driver::Slc(d) => d.set_connection_size(size)?,
            Driver::Cip(d) => d.set_connection_size(size)?,
            Driver::Modbus(_) => return Err(FfiError::Unsupported("set_connection_size")),
            Driver::S7Plus(_) => return Err(FfiError::Unsupported("set_connection_size")),
            Driver::S7(_) => return Err(FfiError::Unsupported("set_connection_size")),
            Driver::OpcUa(_) => return Err(FfiError::Unsupported("set_connection_size")),
        }
        Ok(())
    })
}

/// The socket timeout in seconds in `*out_seconds`, or -1 if the socket blocks forever.
///
/// # Safety
/// `handle` is NULL or a live handle; `out_seconds` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_socket_timeout(
    handle: *const CiplinkDriver,
    out_seconds: *mut f64,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        if out_seconds.is_null() {
            return Err(FfiError::Invalid("output pointer is NULL".into()));
        }
        let t = match &h.driver {
            Driver::Logix(d) => d.socket_timeout(),
            Driver::Slc(d) => d.socket_timeout(),
            Driver::Cip(d) => d.socket_timeout(),
            Driver::Modbus(d) => Some(d.socket_timeout()),
            Driver::S7Plus(d) => d.socket_timeout(),
            Driver::S7(d) => Some(d.socket_timeout()),
            Driver::OpcUa(_) => return Err(FfiError::Unsupported("socket_timeout")),
        };
        // SAFETY: not NULL and the caller passes a writable double.
        unsafe { *out_seconds = t.map_or(-1.0, |t| t.as_secs_f64()) };
        Ok(())
    })
}

/// Sets the socket timeout to `seconds` (a positive finite number), or makes the socket block forever if
/// `seconds` is negative. It applies to an open connection at once. 0, NaN and infinity are invalid arguments.
///
/// # Safety
/// `handle` is NULL or a live handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_set_socket_timeout(
    handle: *const CiplinkDriver,
    seconds: f64,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        let timeout = if seconds < 0.0 {
            None
        } else if seconds.is_finite() && seconds > 0.0 {
            Some(Duration::from_secs_f64(seconds))
        } else {
            return Err(FfiError::Invalid(
                "socket_timeout must be a positive finite number, or negative to block forever"
                    .into(),
            ));
        };
        match &h.driver {
            Driver::Logix(d) => d.set_socket_timeout(timeout)?,
            Driver::Slc(d) => d.set_socket_timeout(timeout)?,
            Driver::Cip(d) => d.set_socket_timeout(timeout)?,
            Driver::Modbus(d) => d.set_socket_timeout(timeout.ok_or_else(|| {
                FfiError::Invalid(
                    "a Modbus driver cannot block forever: socket_timeout must be positive".into(),
                )
            })?)?,
            Driver::S7Plus(d) => d.set_socket_timeout(timeout)?,
            Driver::S7(d) => d.set_socket_timeout(timeout.ok_or_else(|| {
                FfiError::Invalid(
                    "an S7 driver cannot block forever: socket_timeout must be positive".into(),
                )
            })?)?,
            Driver::OpcUa(_) => return Err(FfiError::Unsupported("set_socket_timeout")),
        }
        Ok(())
    })
}

// ------------------------------------------------------------------------------------------------ read / write

/// Reads `count` tags (Logix names such as `udt.member[2]`, or SLC addresses such as `N7:0{3}`) into a JSON
/// array of tag results (see the crate docs), one per tag in order.
///
/// # Safety
/// `tags` points to `count` NUL-terminated strings (may be NULL if `count` is 0); `out_json` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_read(
    handle: *const CiplinkDriver,
    tags: *const *const c_char,
    count: usize,
    out_json: *mut *mut c_char,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        check_out(out_json)?;
        let names = arg_names(tags, count)?;
        let results = h.driver.session("read")?.read(&names)?;
        put_string(out_json, to_json(&results))
    })
}

/// Writes tags from `items_json`, a JSON array of `[tag, value]` pairs, e.g. `[["dint1", 5], ["str1", "hi"]]`,
/// into a JSON array of tag results.
///
/// # Safety
/// `items_json` is a NUL-terminated string; `out_json` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_write(
    handle: *const CiplinkDriver,
    items_json: *const c_char,
    out_json: *mut *mut c_char,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        check_out(out_json)?;
        let (names, values, big) = write_items(items_json)?;
        let pairs: Vec<(&str, Value)> = names.iter().map(String::as_str).zip(values).collect();
        let mut results = h.driver.session("write")?.write(&pairs)?;
        show_big_integers(&mut results, &big);
        put_string(out_json, to_json(&results))
    })
}

/// Per write item, an integer too big for 64 bits as `(the float it was parsed to, as an error message shows it, the
/// integer as written)`: JSON parsing makes it a float, so its `BadValue` message would show `1e+20` for
/// `99999999999999999999`.
type BigIntegers = Vec<Option<(String, String)>>;

/// The integers of `big` back in the messages of their `BadValue` results.
fn show_big_integers(results: &mut [TagResult], big: &BigIntegers) {
    for (r, b) in results.iter_mut().zip(big) {
        if let (Some(e), Some((float, digits))) = (r.error.as_mut(), b)
            && e.kind == ErrorKind::BadValue
        {
            e.message = e.message.replacen(float.as_str(), digits, 1);
        }
    }
}

/// The tags and values of an `items_json` argument (a JSON array of `[tag, value]` pairs), and their
/// [`BigIntegers`].
fn write_items(items_json: *const c_char) -> FfiResult<(Vec<String>, Vec<Value>, BigIntegers)> {
    let text = arg_str(items_json, "items")?;
    let items = match parse_json(text, "items")? {
        Json::Array(items) => items,
        _ => {
            return Err(FfiError::Invalid(
                "items must be a JSON array of [tag, value]".into(),
            ));
        }
    };
    let mut names = Vec::with_capacity(items.len());
    let mut values = Vec::with_capacity(items.len());
    for item in &items {
        match item.as_array().map(Vec::as_slice) {
            Some([Json::String(tag), value]) => {
                values.push(json_value(value)?);
                names.push(tag.clone());
            }
            _ => return Err(FfiError::Invalid("each item must be [tag, value]".into())),
        }
    }
    let mut big = vec![None; values.len()];
    if values
        .iter()
        .any(|v| matches!(v, Value::LReal(f) if f.fract() == 0.0 && f.abs() >= 9.2e18))
    {
        // the text of each value, to find the integers parsed as floats (the shape was checked above)
        let raw: Vec<(String, &serde_json::value::RawValue)> =
            serde_json::from_str(text).map_err(|e| FfiError::Invalid(e.to_string()))?;
        for ((b, (_, raw)), value) in big.iter_mut().zip(&raw).zip(&values) {
            let digits = raw.get().trim();
            let integer = !digits.is_empty()
                && digits
                    .strip_prefix('-')
                    .unwrap_or(digits)
                    .bytes()
                    .all(|c| c.is_ascii_digit());
            if integer && matches!(value, Value::LReal(_)) {
                *b = Some((value.py_repr(), digits.to_owned()));
            }
        }
    }
    Ok((names, values, big))
}

// ------------------------------------------------------------------------------------------------ tags and info

fn logix<'a>(h: &'a CiplinkDriver, what: &'static str) -> FfiResult<&'a LogixDriver> {
    match &h.driver {
        Driver::Logix(d) => Ok(d),
        _ => Err(FfiError::Unsupported(what)),
    }
}

/// The uploaded tag definitions (Logix `tags`) as a JSON object by tag name, as the Python driver's dict.
///
/// # Safety
/// `handle` is NULL or a live handle; `out_json` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_tags(
    handle: *const CiplinkDriver,
    out_json: *mut *mut c_char,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        check_out(out_json)?;
        if let Driver::S7Plus(d) = &h.driver {
            return put_string(out_json, s7plus::tags(d));
        }
        let defs = logix(h, "tags")?.definitions();
        put_string(
            out_json,
            to_json(&WithProbes::new(&defs.tags, &defs.probes)),
        )
    })
}

/// Uploads the tag list of `program` (NULL for controller tags, `"*"` for all, else a program name) as a JSON
/// array of tag dicts (Logix `get_tag_list`). With `cache` the result replaces the cached definitions
/// ([`ciplink_tags`]); `tag_namespace_filter` (NULL or `""` for none) keeps only the tags whose name, without
/// `Program:X.`, starts with it. The `aoi` entries are the probes as of just after the upload.
///
/// # Safety
/// `program` and `tag_namespace_filter` are NULL or NUL-terminated strings; `out_json` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_tag_list(
    handle: *const CiplinkDriver,
    program: *const c_char,
    cache: bool,
    tag_namespace_filter: *const c_char,
    out_json: *mut *mut c_char,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        check_out(out_json)?;
        if let Driver::S7Plus(d) = &h.driver {
            return put_string(out_json, s7plus::tag_list(d)?);
        }
        let d = logix(h, "tag_list")?;
        let program = opt_str(program, "program")?;
        let filter = opt_str(tag_namespace_filter, "tag_namespace_filter")?.unwrap_or("");
        let list = d.get_tag_list(program, cache, filter)?;
        put_string(
            out_json,
            to_json(&WithProbes::new(&list[..], &d.aoi_probes())),
        )
    })
}

/// The definition of a tag or member (Logix `get_tag_info`) as a JSON object, with the AOI probes as of just
/// after the call (an `aoi` entry is missing if the definitions were replaced in between).
///
/// # Safety
/// `tag_name` is a NUL-terminated string; `out_json` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_tag_info(
    handle: *const CiplinkDriver,
    tag_name: *const c_char,
    out_json: *mut *mut c_char,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        check_out(out_json)?;
        let name = arg_str(tag_name, "tag_name")?;
        if let Driver::S7Plus(d) = &h.driver {
            return put_string(out_json, s7plus::tag_info(d, name)?);
        }
        let d = logix(h, "tag_info")?;
        let info = d.get_tag_info(name)?;
        put_string(out_json, to_json(&WithProbes::new(&info, &d.aoi_probes())))
    })
}

/// The structure data types (Logix `data_types`) as a JSON object by type name.
///
/// # Safety
/// `handle` is NULL or a live handle; `out_json` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_data_types(
    handle: *const CiplinkDriver,
    out_json: *mut *mut c_char,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        check_out(out_json)?;
        if let Driver::S7Plus(d) = &h.driver {
            return put_string(out_json, s7plus::data_types(d));
        }
        let defs = logix(h, "data_types")?.definitions();
        put_string(
            out_json,
            to_json(&WithProbes::new(&defs.data_types, &defs.probes)),
        )
    })
}

/// The controller info read on open (Logix `info`) as a JSON object.
///
/// # Safety
/// `handle` is NULL or a live handle; `out_json` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_info(
    handle: *const CiplinkDriver,
    out_json: *mut *mut c_char,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        check_out(out_json)?;
        if let Driver::S7Plus(d) = &h.driver {
            return put_string(out_json, s7plus::plc_info(d, true)?);
        }
        if let Driver::S7(d) = &h.driver {
            return put_string(out_json, to_json(&d.cpu_info()?));
        }
        put_string(out_json, to_json(&logix(h, "info")?.info()))
    })
}

/// Reads the PLC clock (Logix) as a tag result whose value is `{"microseconds": us since 1970 UTC}`.
///
/// # Safety
/// `handle` is NULL or a live handle; `out_json` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_get_plc_time(
    handle: *const CiplinkDriver,
    out_json: *mut *mut c_char,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        check_out(out_json)?;
        let r = logix(h, "get_plc_time")?.get_plc_time()?;
        let mut out = String::new();
        out.push_str(&to_json(&r));
        put_string(out_json, out)
    })
}

/// Sets the PLC clock (Logix) to `microseconds` since 1970 UTC, or to this computer's clock if negative; the
/// result is a tag result.
///
/// # Safety
/// `handle` is NULL or a live handle; `out_json` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_set_plc_time(
    handle: *const CiplinkDriver,
    microseconds: i64,
    out_json: *mut *mut c_char,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        check_out(out_json)?;
        let us = u64::try_from(microseconds).ok();
        let r = logix(h, "set_plc_time")?.set_plc_time(us)?;
        let mut out = String::new();
        out.push_str(&to_json(&r));
        put_string(out_json, out)
    })
}

/// Sends a generic CIP message; the result is a tag result whose value is the reply data as
/// `{"$bytes": hex}` (null if the reply had none). A failed reply status is the result's error.
///
/// # Safety
/// `message` points to a valid [`CiplinkMessage`] whose pointers follow its field docs; `out_json` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_generic_message(
    handle: *const CiplinkDriver,
    message: *const CiplinkMessage,
    out_json: *mut *mut c_char,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        check_out(out_json)?;
        // SAFETY: NULL or a valid message (caller contract).
        let m = unsafe { message.as_ref() }
            .ok_or_else(|| FfiError::Invalid("message is NULL".into()))?;
        let data = if m.request_data_len == 0 {
            Vec::new()
        } else if m.request_data.is_null() {
            return Err(FfiError::Invalid("request_data is NULL".into()));
        } else {
            // SAFETY: not NULL and the caller passes `request_data_len` readable bytes.
            unsafe { std::slice::from_raw_parts(m.request_data, m.request_data_len) }.to_vec()
        };
        let route_path = match opt_str(m.route_path, "route_path")? {
            None => RoutePath::Current,
            Some("") => RoutePath::None,
            Some(t) => RoutePath::Text(t.to_owned()),
        };
        let msg = GenericMessage {
            service: m.service,
            class_code: LogicalValue::Int(m.class_code.into()),
            instance: LogicalValue::Int(m.instance.into()),
            attribute: u32::try_from(m.attribute).ok().map(LogicalValue::from),
            request_data: data,
            name: opt_str(m.name, "name")?.unwrap_or("generic").to_owned(),
            connected: m.connected,
            unconnected_send: m.unconnected_send,
            route_path,
        };
        let reply = match &h.driver {
            Driver::Logix(d) => d.generic_message(&msg)?,
            Driver::Slc(d) => d.generic_message(&msg)?,
            Driver::Cip(d) => d.generic_message(&msg)?,
            Driver::Modbus(_) => return Err(FfiError::Unsupported("generic_message")),
            Driver::S7Plus(_) => return Err(FfiError::Unsupported("generic_message")),
            Driver::S7(_) => return Err(FfiError::Unsupported("generic_message")),
            Driver::OpcUa(_) => return Err(FfiError::Unsupported("generic_message")),
        };
        let mut out = String::new();
        out.push_str(&to_json(&reply.tag));
        put_string(out_json, out)
    })
}

/// Which raw send of [`raw_send`].
#[derive(Clone, Copy)]
enum Raw {
    Connected,
    Unconnected,
}

fn raw_send(
    handle: *const CiplinkDriver,
    kind: Raw,
    message: *const u8,
    message_len: usize,
    out_reply: *mut *mut u8,
    out_reply_len: *mut usize,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        check_out(out_reply)?;
        if out_reply_len.is_null() {
            return Err(FfiError::Invalid("output pointer is NULL".into()));
        }
        let message = opt_bytes(message, message_len, "message")?.unwrap_or_default();
        let cip = match &h.driver {
            Driver::Logix(d) => {
                let reply = match kind {
                    Raw::Connected => d.send_connected_raw(message)?,
                    Raw::Unconnected => d.send_unconnected_raw(message)?,
                };
                return put_bytes(out_reply, out_reply_len, reply);
            }
            Driver::Slc(d) => {
                let reply = match kind {
                    Raw::Connected => d.send_connected_raw(message)?,
                    Raw::Unconnected => d.send_unconnected_raw(message)?,
                };
                return put_bytes(out_reply, out_reply_len, reply);
            }
            Driver::Cip(d) => d,
            Driver::Modbus(_) => return Err(FfiError::Unsupported("raw CIP send")),
            Driver::S7Plus(_) => return Err(FfiError::Unsupported("raw CIP send")),
            Driver::S7(_) => return Err(FfiError::Unsupported("raw CIP send")),
            Driver::OpcUa(_) => return Err(FfiError::Unsupported("raw CIP send")),
        };
        let reply = match kind {
            Raw::Connected => cip.send_connected_raw(message)?,
            Raw::Unconnected => cip.send_unconnected_raw(message)?,
        };
        put_bytes(out_reply, out_reply_len, reply)
    })
}

/// Sends a raw connected CIP message (service, request path and data, without the sequence count) in a
/// SendUnitData over the current CIP connection, with the driver's next sequence count, and returns the raw
/// reply frame (encapsulation header included) in `*out_reply` / `*out_reply_len`; free it with
/// [`ciplink_bytes_free`]. It does not make the Forward Open: open the connection first (a Logix
/// [`ciplink_open`] does), or send a connected [`ciplink_generic_message`]. The reply is not checked; a
/// connection failure is a [`CiplinkStatus::Comm`] error.
///
/// # Safety
/// `message` is NULL (with length 0) or `message_len` readable bytes; `out_reply` and `out_reply_len` are
/// writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_send_connected(
    handle: *const CiplinkDriver,
    message: *const u8,
    message_len: usize,
    out_reply: *mut *mut u8,
    out_reply_len: *mut usize,
) -> CiplinkStatus {
    raw_send(
        handle,
        Raw::Connected,
        message,
        message_len,
        out_reply,
        out_reply_len,
    )
}

/// Sends a raw unconnected CIP message (service, request path and data; wrap it in an Unconnected Send
/// yourself to route it) in a SendRRData over the session and returns the raw reply frame, as
/// [`ciplink_send_connected`].
///
/// # Safety
/// As [`ciplink_send_connected`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_send_unconnected(
    handle: *const CiplinkDriver,
    message: *const u8,
    message_len: usize,
    out_reply: *mut *mut u8,
    out_reply_len: *mut usize,
) -> CiplinkStatus {
    raw_send(
        handle,
        Raw::Unconnected,
        message,
        message_len,
        out_reply,
        out_reply_len,
    )
}

// ------------------------------------------------------------------------------------------------ controller info

/// Reads the controller program name (Logix `get_plc_name`) as a JSON string.
///
/// # Safety
/// `handle` is NULL or a live handle; `out_json` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_get_plc_name(
    handle: *const CiplinkDriver,
    out_json: *mut *mut c_char,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        check_out(out_json)?;
        if let Driver::S7Plus(d) = &h.driver {
            return put_string(out_json, s7plus::plc_name(d)?);
        }
        let name = logix(h, "get_plc_name")?.get_plc_name()?;
        put_string(out_json, Json::String(name).to_string())
    })
}

/// Reads the controller identity and keyswitch (Logix `get_plc_info`) as a JSON object.
///
/// # Safety
/// `handle` is NULL or a live handle; `out_json` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_get_plc_info(
    handle: *const CiplinkDriver,
    out_json: *mut *mut c_char,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        check_out(out_json)?;
        if let Driver::S7Plus(d) = &h.driver {
            return put_string(out_json, s7plus::plc_info(d, false)?);
        }
        if let Driver::S7(d) = &h.driver {
            return put_string(out_json, to_json(&d.cpu_info()?));
        }
        put_string(
            out_json,
            to_json(&logix(h, "get_plc_info")?.get_plc_info()?),
        )
    })
}

/// Reads the identity of the module in `slot` of the backplane (`get_module_info`) as a JSON object.
///
/// # Safety
/// `handle` is NULL or a live handle; `out_json` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_get_module_info(
    handle: *const CiplinkDriver,
    slot: i64,
    out_json: *mut *mut c_char,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        check_out(out_json)?;
        let id = match &h.driver {
            Driver::Logix(d) => d.get_module_info(slot)?,
            Driver::Slc(d) => d.get_module_info(slot)?,
            Driver::Cip(d) => d.get_module_info(slot)?,
            Driver::Modbus(_) => return Err(FfiError::Unsupported("get_module_info")),
            Driver::S7Plus(_) => return Err(FfiError::Unsupported("get_module_info")),
            Driver::S7(_) => return Err(FfiError::Unsupported("get_module_info")),
            Driver::OpcUa(_) => return Err(FfiError::Unsupported("get_module_info")),
        };
        put_string(out_json, to_json(&id))
    })
}

/// Checks the controller's tag table version (Logix `check_tag_table`) and reloads the tag list if it changed;
/// `*out_changed` is true if it did.
///
/// # Safety
/// `handle` is NULL or a live handle; `out_changed` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_check_tag_table(
    handle: *const CiplinkDriver,
    out_changed: *mut bool,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        if out_changed.is_null() {
            return Err(FfiError::Invalid("output pointer is NULL".into()));
        }
        let changed = logix(h, "check_tag_table")?.check_tag_table()?;
        // SAFETY: not NULL and the caller passes a writable bool.
        unsafe { *out_changed = changed };
        Ok(())
    })
}

/// The tag table version the tag list was loaded at (Logix) as a JSON array `[edit counter, ..., ...]` of five
/// numbers, or `null` if unknown.
///
/// # Safety
/// `handle` is NULL or a live handle; `out_json` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_tag_table_version(
    handle: *const CiplinkDriver,
    out_json: *mut *mut c_char,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        check_out(out_json)?;
        let v = logix(h, "tag_table_version")?.tag_table_version();
        let j = match v {
            None => Json::Null,
            Some((a, b, c, d, e)) => {
                Json::Array(vec![a.into(), b.into(), c.into(), d.into(), e.into()])
            }
        };
        put_string(out_json, j.to_string())
    })
}

fn arg_names<'a>(tags: *const *const c_char, count: usize) -> FfiResult<Vec<&'a str>> {
    let ptrs: &[*const c_char] = if count == 0 {
        &[]
    } else if tags.is_null() {
        return Err(FfiError::Invalid("tags is NULL".into()));
    } else {
        // SAFETY: not NULL, and the caller passes `count` readable pointers.
        unsafe { std::slice::from_raw_parts(tags, count) }
    };
    ptrs.iter().map(|p| arg_str(*p, "tag name")).collect()
}

fn text_encoding(name: Option<&str>) -> FfiResult<TextEncoding> {
    match name.unwrap_or("utf-8") {
        "utf-8" | "utf8" => Ok(TextEncoding::Utf8),
        "ascii" => Ok(TextEncoding::Ascii),
        "latin-1" | "latin1" | "iso8859-1" | "iso-8859-1" => Ok(TextEncoding::Latin1),
        "cp1252" | "windows-1252" => Ok(TextEncoding::Cp1252),
        other => Err(FfiError::Invalid(format!(
            "unsupported description encoding {other:?} (utf-8, ascii, latin-1 or cp1252)"
        ))),
    }
}

/// Reads `count` tags as [`ciplink_read`] does, but chooses what to request (Logix `read_planned`): members of one
/// structure, or elements of one atomic array, are read through one read when that is cheaper at the connection's
/// size. `together` names `together_count` structures (NULL and 0 for none) whose requested members must come from one
/// reply, whatever it costs; if they cannot, those tags get an error.
///
/// # Safety
/// `tags` points to `count` and `together` to `together_count` NUL-terminated strings; `out_json` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_read_planned(
    handle: *const CiplinkDriver,
    tags: *const *const c_char,
    count: usize,
    together: *const *const c_char,
    together_count: usize,
    out_json: *mut *mut c_char,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        check_out(out_json)?;
        let names = arg_names(tags, count)?;
        let together = arg_names(together, together_count)?;
        let results = logix(h, "read_planned")?.read_planned(&names, &together)?;
        put_string(out_json, to_json(&results))
    })
}

/// Reads the Descriptions of `count` tags (Logix `get_tag_descriptions`) into a JSON array of tag results whose
/// value is the Description text. `language` is the language code (0x7F for the project default); `encoding` is
/// NULL for utf-8, or `ascii`, `latin-1` or `cp1252`.
///
/// # Safety
/// `tags` points to `count` NUL-terminated strings; `encoding` is NULL or a NUL-terminated string; `out_json`
/// is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_get_tag_descriptions(
    handle: *const CiplinkDriver,
    tags: *const *const c_char,
    count: usize,
    language: u16,
    encoding: *const c_char,
    out_json: *mut *mut c_char,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        check_out(out_json)?;
        let names = arg_names(tags, count)?;
        let encoding = text_encoding(opt_str(encoding, "encoding")?)?;
        let results =
            logix(h, "get_tag_descriptions")?.get_tag_descriptions(&names, language, encoding)?;
        put_string(out_json, to_json(&results))
    })
}

/// Authenticates the connection for metadata reads (Logix `authenticate_metadata`); the result is a tag result
/// whose value is `true` on success, and a refused handshake is the result's error. It applies to the current
/// connection only (call again after a reconnect).
///
/// Pass both `certificate` and `private_key_der` (an unencrypted PKCS #1 or PKCS #8 DER RSA key) for
/// caller-supplied credentials, or both NULL for the bundled ones. Credentials that do not parse, lack the
/// metadata claim or do not match each other are a [`CiplinkStatus::Request`] error.
///
/// # Safety
/// `certificate` is NULL or `certificate_len` readable bytes, likewise `private_key_der`; `out_json` is
/// writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_authenticate_metadata(
    handle: *const CiplinkDriver,
    certificate: *const u8,
    certificate_len: usize,
    private_key_der: *const u8,
    private_key_der_len: usize,
    out_json: *mut *mut c_char,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        check_out(out_json)?;
        let d = logix(h, "authenticate_metadata")?;
        let cert = opt_bytes(certificate, certificate_len, "certificate")?;
        let key = opt_bytes(private_key_der, private_key_der_len, "private_key_der")?;
        let credentials = match (cert, key) {
            (None, None) => None,
            (Some(cert), Some(key)) => Some(LogixMetadataCredentials::new(cert, key)?),
            _ => {
                return Err(FfiError::Invalid(
                    "pass both certificate and private_key_der, or neither for the bundled credentials"
                        .into(),
                ));
            }
        };
        let r = d.authenticate_metadata(credentials.as_ref());
        put_string(out_json, to_json(&r))
    })
}

fn slc<'a>(h: &'a CiplinkDriver, what: &'static str) -> FfiResult<&'a SlcDriver> {
    match &h.driver {
        Driver::Slc(d) => Ok(d),
        _ => Err(FfiError::Unsupported(what)),
    }
}

/// Reads the SLC processor type (`get_processor_type`) as a JSON string, or `null` if not known.
///
/// # Safety
/// `handle` is NULL or a live handle; `out_json` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_slc_processor_type(
    handle: *const CiplinkDriver,
    out_json: *mut *mut c_char,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        check_out(out_json)?;
        let t = slc(h, "get_processor_type")?.get_processor_type()?;
        put_string(out_json, t.map_or(Json::Null, Json::String).to_string())
    })
}

/// Reads `num_data_logs` records of SLC data log queue `queue_num` (`get_datalog_queue`) as a JSON array (an
/// entry is `null` where a record could not be read).
///
/// # Safety
/// `handle` is NULL or a live handle; `out_json` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_slc_datalog_queue(
    handle: *const CiplinkDriver,
    num_data_logs: usize,
    queue_num: u8,
    out_json: *mut *mut c_char,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        check_out(out_json)?;
        let logs = slc(h, "get_datalog_queue")?.get_datalog_queue(num_data_logs, queue_num)?;
        let mut out = String::from("[");
        for (i, v) in logs.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            match v {
                Some(v) => out.push_str(&to_json(v)),
                None => out.push_str("null"),
            }
        }
        out.push(']');
        put_string(out_json, out)
    })
}

/// Reads the SLC data file directory (`get_file_directory`) as a JSON object
/// `{"N7": {"elements": n, "length": bytes}, ...}`.
///
/// # Safety
/// `handle` is NULL or a live handle; `out_json` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_slc_file_directory(
    handle: *const CiplinkDriver,
    out_json: *mut *mut c_char,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        check_out(out_json)?;
        let files = slc(h, "get_file_directory")?.get_file_directory()?;
        let obj: Map<String, Json> = files
            .into_iter()
            .map(|(name, f)| {
                let mut m = Map::new();
                m.insert("elements".into(), f.elements.into());
                m.insert("length".into(), f.length.into());
                (name, Json::Object(m))
            })
            .collect();
        put_string(out_json, Json::Object(obj).to_string())
    })
}

// ------------------------------------------------------------------------------------------------ browsing

/// Called by [`ciplink_scan_port`] with each node as it answers, as a JSON object (valid only during the call);
/// return false to stop the scan.
pub type CiplinkNodeCallback =
    Option<unsafe extern "C" fn(user: *mut c_void, node_json: *const c_char) -> bool>;

fn port_json(p: &PortInfo) -> Json {
    serde_json::json!({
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

fn node_json(n: &Node) -> FfiResult<Json> {
    let identity = match &n.identity {
        Some(id) => serde_json::to_value(id).unwrap_or_default(),
        None => Json::Null,
    };
    let app = match &n.app {
        Some(app) => serde_json::to_value(app.to_value()).unwrap_or_default(),
        None => Json::Null,
    };
    Ok(serde_json::json!({
        "route": n.route,
        "address": n.address,
        "identity": identity,
        "error": n.error,
        "app": app,
    }))
}

/// The addresses of a `nodes_json` argument: NULL for the port's own, else a JSON array of strings or numbers.
fn node_list(nodes_json: *const c_char) -> FfiResult<Option<Vec<String>>> {
    let Some(text) = opt_str(nodes_json, "nodes_json")? else {
        return Ok(None);
    };
    match parse_json(text, "nodes_json")? {
        Json::Array(items) => Ok(Some(
            items
                .iter()
                .map(|j| match j {
                    Json::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .collect(),
        )),
        _ => Err(FfiError::Invalid("nodes_json is not a JSON array".into())),
    }
}

/// Reads the identity of the device at `route` (NULL or `""` for the device at the driver's IP address,
/// `"bp/3"` the module in slot 3 of its backplane, `"bp/2/enet/192.168.1.10"` a device behind the module in
/// slot 2) as a JSON object.
///
/// # Safety
/// `handle` is NULL or a live handle; `route` is NULL or a NUL-terminated string; `out_json` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_get_identity(
    handle: *const CiplinkDriver,
    route: *const c_char,
    out_json: *mut *mut c_char,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        check_out(out_json)?;
        let route = opt_str(route, "route")?.unwrap_or("");
        let id = match &h.driver {
            Driver::Logix(d) => d.identity_at(route)?,
            Driver::Slc(d) => d.identity_at(route)?,
            Driver::Cip(d) => d.identity_at(route)?,
            Driver::Modbus(_) => return Err(FfiError::Unsupported("get_identity")),
            Driver::S7Plus(_) => return Err(FfiError::Unsupported("get_identity")),
            Driver::S7(_) => return Err(FfiError::Unsupported("get_identity")),
            Driver::OpcUa(_) => return Err(FfiError::Unsupported("get_identity")),
        };
        put_string(out_json, to_json(&id))
    })
}

/// Reads what the ciplink device at `route` runs (its ciplink object) as a JSON object, or `null` for any other
/// device: `{"name": str, "version": str, "detail": str, "summary": str, "ciplink_version": str, "assemblies":
/// [{"instance": int, "kind": str, "size": int}], "connections": [{"kind": str, "originator": str, "o_t_rpi_us":
/// int, "t_o_rpi_us": int, "multicast": bool, "input": int, "output": int (exclusive owners only)}]}`. `summary` is
/// the line a device browser shows, e.g. `"Station · station 2 · owned by 10.0.0.5, RPI 20 ms"`.
///
/// # Safety
/// `handle` is NULL or a live handle; `route` is NULL or a NUL-terminated string; `out_json` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_get_app(
    handle: *const CiplinkDriver,
    route: *const c_char,
    out_json: *mut *mut c_char,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        check_out(out_json)?;
        let route = opt_str(route, "route")?.unwrap_or("");
        let app = match &h.driver {
            Driver::Logix(d) => d.app_at(route)?,
            Driver::Slc(d) => d.app_at(route)?,
            Driver::Cip(d) => d.app_at(route)?,
            Driver::Modbus(_) => return Err(FfiError::Unsupported("get_app")),
            Driver::S7Plus(_) => return Err(FfiError::Unsupported("get_app")),
            Driver::S7(_) => return Err(FfiError::Unsupported("get_app")),
            Driver::OpcUa(_) => return Err(FfiError::Unsupported("get_app")),
        };
        let json = match app {
            Some(app) => to_json(&app.to_value()),
            None => "null".to_owned(),
        };
        put_string(out_json, json)
    })
}

/// Reads the ports of the device at `route` (its Port Object, like the networks RSWho shows under a device) as a
/// JSON array of `{"number": int, "type": int, "type_name": str, "name": str, "address": null|str, "ip":
/// null|str, "netmask": null|str, "nodes": null|[str]}`; `nodes` are the addresses [`ciplink_browse_port`] probes
/// (the slots, or every host of an EtherNet/IP port's subnet, at most a /24).
///
/// # Safety
/// `handle` is NULL or a live handle; `route` is NULL or a NUL-terminated string; `out_json` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_get_ports(
    handle: *const CiplinkDriver,
    route: *const c_char,
    out_json: *mut *mut c_char,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        check_out(out_json)?;
        let route = opt_str(route, "route")?.unwrap_or("");
        let ports = match &h.driver {
            Driver::Logix(d) => d.ports_at(route)?,
            Driver::Slc(d) => d.ports_at(route)?,
            Driver::Cip(d) => d.ports_at(route)?,
            Driver::Modbus(_) => return Err(FfiError::Unsupported("get_ports")),
            Driver::S7Plus(_) => return Err(FfiError::Unsupported("get_ports")),
            Driver::S7(_) => return Err(FfiError::Unsupported("get_ports")),
            Driver::OpcUa(_) => return Err(FfiError::Unsupported("get_ports")),
        };
        put_string(
            out_json,
            Json::Array(ports.iter().map(port_json).collect()).to_string(),
        )
    })
}

/// Probes every address on `port` of the device at `route` for its identity, like expanding a backplane or
/// network in RSWho, from `workers` connections of their own at once (each missing device may cost the bridge's
/// ~4 s timeout). `nodes_json` is NULL for the port's own addresses, or a JSON array of them. The nodes in
/// address order as a JSON array of `{"route": str, "address": str, "identity": null|object, "error": null|str,
/// "app": null|object}` (`app` as [`ciplink_get_app`], read only for a ciplink device at an IP address).
///
/// # Safety
/// `handle` is NULL or a live handle; `route` and `nodes_json` are NULL or NUL-terminated strings; `out_json`
/// is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_browse_port(
    handle: *const CiplinkDriver,
    route: *const c_char,
    port: u16,
    nodes_json: *const c_char,
    workers: usize,
    out_json: *mut *mut c_char,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        check_out(out_json)?;
        let route = opt_str(route, "route")?.unwrap_or("");
        let nodes = node_list(nodes_json)?;
        let nodes = nodes.as_deref();
        let found = match &h.driver {
            Driver::Logix(d) => d.browse_port(route, port, nodes, workers)?,
            Driver::Slc(d) => d.browse_port(route, port, nodes, workers)?,
            Driver::Cip(d) => d.browse_port(route, port, nodes, workers)?,
            Driver::Modbus(_) => return Err(FfiError::Unsupported("browse_port")),
            Driver::S7Plus(_) => return Err(FfiError::Unsupported("browse_port")),
            Driver::S7(_) => return Err(FfiError::Unsupported("browse_port")),
            Driver::OpcUa(_) => return Err(FfiError::Unsupported("browse_port")),
        };
        let found = found.iter().map(node_json).collect::<FfiResult<Vec<_>>>()?;
        put_string(out_json, Json::Array(found).to_string())
    })
}

/// [`ciplink_browse_port`], calling `callback` on this thread with each node as it answers (in any order), until
/// it returns false.
///
/// # Safety
/// `handle` is NULL or a live handle; `route` and `nodes_json` are NULL or NUL-terminated strings; `callback` is
/// a function that does not unwind, and `user` is whatever it expects.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_scan_port(
    handle: *const CiplinkDriver,
    route: *const c_char,
    port: u16,
    nodes_json: *const c_char,
    workers: usize,
    callback: CiplinkNodeCallback,
    user: *mut c_void,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        let callback = callback.ok_or_else(|| FfiError::Invalid("callback is NULL".into()))?;
        let route = opt_str(route, "route")?.unwrap_or("");
        let nodes = node_list(nodes_json)?;
        let nodes = nodes.as_deref();
        let mut failed = None;
        let mut found = |node: Node| match node_json(&node).and_then(|j| {
            CString::new(j.to_string())
                .map_err(|_| FfiError::Invalid("node contains a NUL byte".into()))
        }) {
            // SAFETY: the caller passes a callback taking `user` and a string valid during the call.
            Ok(text) => unsafe { callback(user, text.as_ptr()) },
            Err(err) => {
                failed = Some(err);
                false
            }
        };
        match &h.driver {
            Driver::Logix(d) => d.scan_port(route, port, nodes, workers, &mut found)?,
            Driver::Slc(d) => d.scan_port(route, port, nodes, workers, &mut found)?,
            Driver::Cip(d) => d.scan_port(route, port, nodes, workers, &mut found)?,
            Driver::Modbus(_) => return Err(FfiError::Unsupported("scan_port")),
            Driver::S7Plus(_) => return Err(FfiError::Unsupported("scan_port")),
            Driver::S7(_) => return Err(FfiError::Unsupported("scan_port")),
            Driver::OpcUa(_) => return Err(FfiError::Unsupported("scan_port")),
        }
        failed.map_or(Ok(()), Err)
    })
}

// ------------------------------------------------------------------------------------------------ discovery

/// Identifies the device at `path` with ListIdentity: a JSON object, or `null` if it refused.
///
/// # Safety
/// `path` is a NUL-terminated string; `out_json` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_list_identity(
    path: *const c_char,
    out_json: *mut *mut c_char,
) -> CiplinkStatus {
    guard(None, || {
        check_out(out_json)?;
        let path = arg_str(path, "path")?;
        put_string(out_json, to_json(&CipDriver::list_identity(path)?))
    })
}

/// Broadcasts ListIdentity to `broadcast` (NULL for `255.255.255.255`) and returns the devices that answered as
/// a JSON array. Takes a few seconds.
///
/// # Safety
/// `broadcast` is NULL or a NUL-terminated string; `out_json` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_discover(
    broadcast: *const c_char,
    out_json: *mut *mut c_char,
) -> CiplinkStatus {
    guard(None, || {
        check_out(out_json)?;
        let broadcast = opt_str(broadcast, "broadcast")?.unwrap_or("255.255.255.255");
        put_string(out_json, to_json(&CipDriver::discover(broadcast)))
    })
}

// ------------------------------------------------------------------------------------------------ trends

/// A running controller-side trend, made by [`ciplink_trend_start`] and freed with [`ciplink_trend_free`].
/// The trend functions report failures on the calling thread: [`ciplink_last_error`] with NULL.
pub struct CiplinkTrend {
    trend: Trend,
}

fn trend_options(o: &Map<String, Json>) -> FfiResult<TrendOptions> {
    let d = TrendOptions::default();
    let period = match o.get("period_ms") {
        None => d.period,
        Some(j) => j
            .as_f64()
            .filter(|ms| ms.is_finite() && *ms > 0.0)
            .map(|ms| Duration::from_micros((ms * 1000.0).round() as u64))
            .ok_or_else(|| {
                FfiError::Invalid("option period_ms must be a positive number".into())
            })?,
    };
    let capacity = match o.get("capacity") {
        None => d.capacity,
        Some(j) => j
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| FfiError::Invalid("option capacity must be a sample count".into()))?,
    };
    let duration = match o.get("duration") {
        None | Some(Json::Null) => None,
        Some(j) => Some(
            j.as_f64()
                .filter(|s| s.is_finite() && *s > 0.0)
                .map(Duration::from_secs_f64)
                .ok_or_else(|| {
                    FfiError::Invalid("option duration must be seconds or null".into())
                })?,
        ),
    };
    Ok(TrendOptions {
        period,
        capacity,
        duration,
    })
}

/// Runs a trend entry point; a NULL trend is an invalid argument.
fn with_trend(
    trend: *const CiplinkTrend,
    f: impl FnOnce(&Trend) -> FfiResult<()>,
) -> CiplinkStatus {
    // SAFETY: the caller passes NULL or a live trend from `ciplink_trend_start` not yet freed.
    match unsafe { trend.as_ref() } {
        Some(t) => guard(None, || f(&t.trend)),
        None => guard(None, || {
            Err(FfiError::Invalid("trend handle is NULL".into()))
        }),
    }
}

/// Starts a controller-side trend of `count` tags on a connection of its own (Logix only): the controller
/// samples them every period into its trend buffer and a worker thread uploads the samples. A pen is an atomic
/// tag, member or array element of up to 32 bits (BOOL, SINT, INT, DINT, USINT, UINT, UDINT, REAL) or a bit
/// (`Tag.3`); anything else is a [`CiplinkStatus::Request`] error.
///
/// `options_json` may be NULL or `{}`; keys (all optional): `period_ms` (default 10, 1 or more, whole
/// microseconds), `capacity` (samples kept until read, the oldest dropped when full, default 4096), `duration`
/// (seconds, null to run until closed).
///
/// # Safety
/// `handle` is NULL or a live handle; `tags` points to `count` NUL-terminated strings; `options_json` is NULL or
/// NUL-terminated; `out` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_trend_start(
    handle: *const CiplinkDriver,
    tags: *const *const c_char,
    count: usize,
    options_json: *const c_char,
    out: *mut *mut CiplinkTrend,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        check_out(out)?;
        let names = arg_names(tags, count)?;
        let options = trend_options(&options_map(options_json)?)?;
        let trend = logix(h, "trend")?.trend(&names, options)?;
        // SAFETY: `out` was checked not NULL by check_out.
        unsafe { *out = Box::into_raw(Box::new(CiplinkTrend { trend })) };
        Ok(())
    })
}

/// Takes the samples uploaded since the last read, oldest first, as a JSON array of `{"timestamp_us": int,
/// "elapsed_us": int, "values": [value per pen]}` (`timestamp_us` is the controller time, microseconds since 1970
/// UTC). Once the trend failed and every sample was taken, returns its error.
///
/// # Safety
/// `trend` is NULL or a live trend; `out_json` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_trend_read(
    trend: *const CiplinkTrend,
    out_json: *mut *mut c_char,
) -> CiplinkStatus {
    with_trend(trend, |t| {
        check_out(out_json)?;
        let samples = t.read()?;
        let mut out = String::with_capacity(64 * samples.len() + 2);
        out.push('[');
        for (i, s) in samples.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let _ = write!(
                out,
                "{{\"timestamp_us\":{},\"elapsed_us\":{},\"values\":",
                s.timestamp_us, s.elapsed_us
            );
            out.push_str(&to_json(&s.values));
            out.push('}');
        }
        out.push(']');
        put_string(out_json, out)
    })
}

/// The trend's state as JSON: `{"pens": [{"tag": str, "type": str}], "period_us": int, "start_time_us": int,
/// "running": bool, "received": int, "dropped": int, "error": null|str}`.
///
/// # Safety
/// `trend` is NULL or a live trend; `out_json` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_trend_info(
    trend: *const CiplinkTrend,
    out_json: *mut *mut c_char,
) -> CiplinkStatus {
    with_trend(trend, |t| {
        check_out(out_json)?;
        let pens: Vec<Json> = t
            .pens()
            .iter()
            .map(|p| serde_json::json!({"tag": p.tag, "type": p.data_type}))
            .collect();
        let info = serde_json::json!({
            "pens": pens,
            "period_us": t.period().as_micros() as u64,
            "start_time_us": t.start_time_us(),
            "running": t.running(),
            "received": t.received(),
            "dropped": t.dropped(),
            "error": t.error().map(|e| e.to_string()),
        });
        put_string(out_json, info.to_string())
    })
}

/// Stops the trend and waits for its cleanup; the samples uploaded until then can still be read. Returns the
/// trend's error if it failed.
///
/// # Safety
/// `trend` is NULL or a live trend.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_trend_close(trend: *const CiplinkTrend) -> CiplinkStatus {
    with_trend(trend, |t| Ok(t.close()?))
}

/// Frees a trend; a running one is stopped without waiting (the cleanup finishes in the background). NULL is
/// ignored.
///
/// # Safety
/// `trend` is NULL or a trend from [`ciplink_trend_start`] not yet freed, and no other thread is using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_trend_free(trend: *mut CiplinkTrend) {
    if !trend.is_null() {
        // SAFETY: made by Box::into_raw in `ciplink_trend_start`, freed once (caller contract).
        let _ = catch_unwind(|| drop(unsafe { Box::from_raw(trend) }));
    }
}

// ------------------------------------------------------------------------------------------------ tag server

/// A tag server running in this process on threads of its own (see the `ciplink-server` crate), made by
/// [`ciplink_server_start`] and stopped and freed with [`ciplink_server_stop`]. The server functions report
/// failures on the calling thread: [`ciplink_last_error`] with NULL.
pub struct CiplinkServer {
    handle: Mutex<Option<ciplink_server::ServerHandle>>,
}

/// Runs a server entry point; a NULL server is an invalid argument.
fn with_server(
    server: *const CiplinkServer,
    f: impl FnOnce(&CiplinkServer) -> FfiResult<()>,
) -> CiplinkStatus {
    // SAFETY: the caller passes NULL or a live server from `ciplink_server_start` not yet stopped.
    match unsafe { server.as_ref() } {
        Some(s) => guard(None, || f(s)),
        None => guard(None, || {
            Err(FfiError::Invalid("server handle is NULL".into()))
        }),
    }
}

/// Starts the tag server of a config file (the TOML file of `ciplink-server run --config`) and returns once it
/// listens. A config that cannot be read or is wrong is an invalid argument; a port that is taken is a
/// [`CiplinkStatus::Comm`] error.
///
/// `options_json` may be NULL or `{}`; keys (all optional): `mock` (serve simulated values from each PLC's
/// `mock_tags` file, default false), `host` and `port` (override the config's; port 0 picks a free port).
///
/// # Safety
/// `config_path` is NUL-terminated; `options_json` is NULL or NUL-terminated; `out` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_server_start(
    config_path: *const c_char,
    options_json: *const c_char,
    out: *mut *mut CiplinkServer,
) -> CiplinkStatus {
    guard(None, || {
        check_out(out)?;
        let path = arg_str(config_path, "config_path")?;
        let options = options_map(options_json)?;
        let mut config =
            ciplink_server::load_config(std::path::Path::new(path)).map_err(FfiError::Invalid)?;
        let mock = get_bool(&options, "mock", false)?;
        match options.get("host") {
            None | Some(Json::Null) => {}
            Some(Json::String(host)) => config.host = host.clone(),
            Some(_) => return Err(FfiError::Invalid("option host must be a string".into())),
        }
        match options.get("port") {
            None | Some(Json::Null) => {}
            Some(j) => {
                config.port = j
                    .as_u64()
                    .and_then(|p| u16::try_from(p).ok())
                    .ok_or_else(|| FfiError::Invalid("option port must be 0 to 65535".into()))?;
            }
        }
        let handle = ciplink_server::ServerHandle::start(config, ciplink_server::factory(mock))
            .map_err(|e| FfiError::Core(Error::comm(CommKind::Connect, e)))?;
        let server = CiplinkServer {
            handle: Mutex::new(Some(handle)),
        };
        // SAFETY: `out` was checked not NULL by check_out.
        unsafe { *out = Box::into_raw(Box::new(server)) };
        Ok(())
    })
}

/// The address the server listens on, e.g. `"127.0.0.1:8765"`; free it with [`ciplink_string_free`].
///
/// # Safety
/// `server` is NULL or a live server; `out` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_server_address(
    server: *const CiplinkServer,
    out: *mut *mut c_char,
) -> CiplinkStatus {
    with_server(server, |s| {
        check_out(out)?;
        let handle = s.handle.lock().unwrap_or_else(|p| p.into_inner());
        let addr = handle
            .as_ref()
            .map(ciplink_server::ServerHandle::addr)
            .ok_or_else(|| FfiError::Invalid("server is stopped".into()))?;
        put_string(out, addr.to_string())
    })
}

/// Stops the server and frees it: pressed momentary buttons are released, the PLC connections closed and the
/// audit log flushed before it returns. NULL is ignored.
///
/// # Safety
/// `server` is NULL or a server from [`ciplink_server_start`] not yet stopped, and no other thread is using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_server_stop(server: *mut CiplinkServer) -> CiplinkStatus {
    if server.is_null() {
        return CiplinkStatus::Ok;
    }
    // SAFETY: made by Box::into_raw in `ciplink_server_start`, freed once (caller contract).
    let server = unsafe { Box::from_raw(server) };
    guard(None, || {
        let handle = server
            .handle
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        match handle {
            Some(h) => h
                .stop()
                .map_err(|e| FfiError::Core(Error::comm(CommKind::Other, e))),
            None => Ok(()),
        }
    })
}

mod adapter;
pub use adapter::CiplinkAdapter;

mod modbus;
mod opcua;
mod s7;
pub use opcua::{ciplink_opcua_browse, ciplink_opcua_new};
mod s7plus;
pub use s7::{ciplink_s7_new, ciplink_s7_pdu_size};
pub use s7plus::{ciplink_s7plus_fingerprint, ciplink_s7plus_new, ciplink_s7plus_refresh_tags};

mod logging;
pub use logging::{CiplinkLogCallback, CiplinkLogLevel, ciplink_set_log_callback};

mod session;
pub use session::{
    CiplinkChanges, CiplinkConnectionCallback, CiplinkConnectionState, CiplinkDone, CiplinkRequest,
    CiplinkSubscription,
};

// ------------------------------------------------------------------------------------------------ errors, memory

/// The message of the latest failed call on `handle`, or of the calling thread's latest failure if `handle` is
/// NULL; NULL if there was none. Free it with [`ciplink_string_free`].
///
/// # Safety
/// `handle` is NULL or a live handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_last_error(handle: *const CiplinkDriver) -> *mut c_char {
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: NULL or a live handle (caller contract).
        let message = match unsafe { handle.as_ref() } {
            Some(h) => h
                .last_error
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone(),
            None => THREAD_ERROR.with(|e| e.borrow().clone()),
        };
        message
            .and_then(|m| CString::new(m.replace('\0', " ")).ok())
            .map_or(ptr::null_mut(), CString::into_raw)
    }))
    .unwrap_or(ptr::null_mut())
}

/// Frees a string returned by the library. NULL is ignored.
///
/// # Safety
/// `s` is NULL or a string returned by this library and not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_string_free(s: *mut c_char) {
    if !s.is_null() {
        // SAFETY: made by CString::into_raw in this library, freed once (caller contract).
        drop(unsafe { CString::from_raw(s) });
    }
}

/// Frees a byte buffer returned by the library, with the length it was returned with. NULL is ignored.
///
/// # Safety
/// `data` is NULL or a buffer returned by this library with length `len`, not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_bytes_free(data: *mut u8, len: usize) {
    if !data.is_null() {
        // SAFETY: made by Box::into_raw of a boxed slice of `len` bytes in put_bytes, freed once (caller
        // contract).
        drop(unsafe { Box::from_raw(ptr::slice_from_raw_parts_mut(data, len)) });
    }
}

/// The library version, a static string (do not free).
#[unsafe(no_mangle)]
pub extern "C" fn ciplink_version() -> *const c_char {
    concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr().cast()
}

/// The ABI version this header describes. It goes up by one with every breaking change of the C ABI (a function
/// removed or its signature, a struct layout, an enum value or an ownership rule changed); additions keep it. A
/// wrapper compares it with [`ciplink_abi_version`] once, before its first call.
pub const CIPLINK_ABI_VERSION: u32 = 1;

/// The ABI version of the loaded library: the [`CIPLINK_ABI_VERSION`] of the header it was built with.
#[unsafe(no_mangle)]
pub extern "C" fn ciplink_abi_version() -> u32 {
    CIPLINK_ABI_VERSION
}

#[cfg(test)]
mod tests;
