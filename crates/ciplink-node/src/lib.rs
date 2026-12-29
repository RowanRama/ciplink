//! The Node.js addon of the npm package `@ciplink/node` (bindings/node), built with napi-rs directly on the Rust core.
//!
//! This is the thin native layer; the package's TypeScript (`bindings/node/src`) wraps it in the public API
//! (driver classes, `EventEmitter` events, async iterators, `AbortSignal`, `CiplinkError`).
//!
//! # Design
//!
//! - One class, [`NativeDriver`], holds any driver kind; a call the kind does not support fails with kind
//!   `unsupported`. [`NativeTrend`], [`NativeServer`] and [`NativeAdapter`] are the trend, tag server and adapter.
//! - Every call that can wait for I/O returns a Promise and never blocks the event loop: reads and writes await the
//!   session's own request handle (a future completed on the driver's session thread); the other calls run on the
//!   blocking thread pool of napi's tokio runtime.
//! - Subscriptions, connection events, port scans, adapter events and the log reach JavaScript through thread-safe
//!   functions, so their callbacks always run on the JavaScript thread. A subscription, a scan and an adapter's
//!   events are delivered from a thread of their own that ends with them.
//! - Errors are JavaScript `Error`s whose message is `ciplink:<kind>:<comm kind>: <message>`; the TypeScript layer
//!   turns them into `CiplinkError`. Per-tag failures are data in the results.
//! - Options cross as the core types' JSON shapes (`docs/dev/json-shapes.md`); tag values cross as JavaScript values
//!   (see `value.rs`: 64-bit integers as `BigInt`, raw bytes as `Buffer`).
//!
//! The crate builds only with its `addon` feature: napi on windows-gnu needs `libnode.dll` at build time, so the
//! workspace's default builds (`cargo build --workspace`) leave napi out and compile an empty library.
#![cfg(feature = "addon")]
#![allow(unsafe_code)] // napi's generated glue and the value conversions call the N-API C functions
#![warn(missing_docs)]

mod driver;
mod extras;
mod value;

pub use driver::{MessageJs, NativeDriver, NativeSubscription, discover, list_identity};
pub use extras::{
    AdapterConfigJs, NativeAdapter, NativeServer, NativeTrend, start_adapter, start_server,
};

use ciplink::session::Canceller;
use ciplink::{CommKind, Error};
use napi::bindgen_prelude::{PromiseRaw, ToNapiValue};
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};
use napi::{Env, Result, Status};
use napi_derive::napi;
use serde_json::Value as Json;
use std::fmt::Display;
use std::sync::{Arc, Mutex, PoisonError, RwLock};

/// The version of the contract between this addon and the package's JavaScript; the JavaScript checks it when it
/// loads the addon. Raise it whenever a native signature the JavaScript calls changes.
pub const ABI_VERSION: u32 = 2;

/// The addon's ABI version, checked by the JavaScript when it loads the addon.
#[napi]
pub fn abi_version() -> u32 {
    ABI_VERSION
}

/// The ciplink version the addon was built from.
#[napi]
pub fn version() -> String {
    env!("CARGO_PKG_VERSION").to_owned()
}

// ------------------------------------------------------------------------------------------------ errors

/// An error the TypeScript layer turns into a `CiplinkError` of `kind` (and `commKind` for a comm error).
pub(crate) fn tagged(kind: &str, comm: Option<CommKind>, message: impl Display) -> napi::Error {
    let comm = comm.map_or("", CommKind::as_str);
    napi::Error::new(
        Status::GenericFailure,
        format!("ciplink:{kind}:{comm}: {message}"),
    )
}

/// A core error as a tagged error: comm (cancelled for a request cancelled before it was sent), data, response or
/// request.
pub(crate) fn core_err(e: Error) -> napi::Error {
    let kind = match &e {
        Error::Comm {
            kind: CommKind::Cancelled,
            ..
        } => "cancelled",
        Error::Comm { .. } => "comm",
        Error::Data(_) | Error::BufferEmpty => "data",
        Error::Response { .. } => "response",
        Error::Request { .. } => "request",
    };
    tagged(kind, e.comm_kind(), e.message())
}

pub(crate) fn invalid(message: impl Display) -> napi::Error {
    tagged("invalid_argument", None, message)
}

pub(crate) fn unsupported(what: &str) -> napi::Error {
    tagged(
        "unsupported",
        None,
        format!("{what} is not supported by this driver"),
    )
}

pub(crate) fn internal(message: impl Display) -> napi::Error {
    tagged("internal", None, message)
}

/// A core type as its JSON shape (`docs/dev/json-shapes.md`).
pub(crate) fn to_json(v: &impl serde::Serialize) -> Result<Json> {
    serde_json::to_value(v).map_err(internal)
}

/// Runs `f` on the blocking thread pool; the promise settles with its result. A panic rejects it (kind internal).
pub(crate) fn blocking<T, F>(env: &Env, f: F) -> Result<PromiseRaw<'_, T>>
where
    T: ToNapiValue + Send + 'static,
    F: FnOnce() -> Result<T> + Send + 'static,
{
    env.spawn_future(async move {
        napi::tokio::task::spawn_blocking(f)
            .await
            .map_err(internal)?
    })
}

// ------------------------------------------------------------------------------------------------ cancel

/// Cancels the reads and writes it is passed to: those still waiting in their driver's queue are never sent. The
/// TypeScript layer makes one for each `AbortSignal`.
#[napi]
#[derive(Default)]
pub struct CancelToken {
    state: Arc<Mutex<TokenState>>,
}

/// Whether a [`CancelToken`] was cancelled, for a thread that checks it.
pub(crate) struct TokenFlag(Arc<Mutex<TokenState>>);

impl TokenFlag {
    pub(crate) fn is_cancelled(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .cancelled
    }
}

#[derive(Default)]
struct TokenState {
    cancelled: bool,
    requests: Vec<Canceller>,
}

#[napi]
impl CancelToken {
    /// A token that has not been cancelled.
    #[napi(constructor)]
    pub fn new() -> Self {
        Self::default()
    }

    /// Cancels every request passed this token, and those passed it later. True if one of them was still queued
    /// (it will not be sent).
    #[napi]
    pub fn cancel(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.cancelled = true;
        let mut any = false;
        for c in state.requests.drain(..) {
            any |= c.cancel();
        }
        any
    }
}

impl CancelToken {
    /// The token's flag, for a thread to check.
    pub(crate) fn flag(&self) -> TokenFlag {
        TokenFlag(Arc::clone(&self.state))
    }

    /// Adds a request: cancelled at once if the token already is.
    pub(crate) fn add(&self, canceller: Canceller) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.cancelled {
            canceller.cancel();
        } else {
            state.requests.push(canceller);
        }
    }
}

// ------------------------------------------------------------------------------------------------ log

/// A record of the log callback.
#[napi(object)]
pub struct LogRecord {
    /// 1 error, 2 warn, 3 info, 4 debug, 5 trace.
    pub level: u32,
    /// The Rust module that logged, e.g. `ciplink::session`, or `ciplink::traffic` for the hex dump.
    pub target: String,
    /// The message.
    pub message: String,
}

/// The log callback: called on the JavaScript thread; weak, so it never keeps the process alive.
type LogFn = ThreadsafeFunction<LogRecord, (), LogRecord, Status, false, true>;

static LOG: RwLock<Option<LogFn>> = RwLock::new(None);

/// Whether this addon's logger is the process's `log` logger (None until the first callback is set).
static INSTALLED: Mutex<Option<bool>> = Mutex::new(None);

struct Logger;

impl log::Log for Logger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let sink = LOG.read().unwrap_or_else(PoisonError::into_inner);
        if let Some(f) = sink.as_ref() {
            let level = match record.level() {
                log::Level::Error => 1,
                log::Level::Warn => 2,
                log::Level::Info => 3,
                log::Level::Debug => 4,
                log::Level::Trace => 5,
            };
            let entry = LogRecord {
                level,
                target: record.target().to_owned(),
                message: record.args().to_string(),
            };
            f.call(entry, ThreadsafeFunctionCallMode::NonBlocking);
        }
    }

    fn flush(&self) {}
}

static LOGGER: Logger = Logger;

/// Passes the core's log records at `level` (1 error to 5 trace) or more severe to `callback`; no callback turns
/// logging off. For the whole process. The hex dump of the session option `hex_dump` is level 4 (debug), target
/// `ciplink::traffic`. Fails (kind unsupported) if another Rust logger is installed in this process.
#[napi]
pub fn set_log_callback(callback: Option<LogFn>, level: u32) -> Result<()> {
    let filter = match level {
        0 => log::LevelFilter::Off,
        1 => log::LevelFilter::Error,
        2 => log::LevelFilter::Warn,
        3 => log::LevelFilter::Info,
        4 => log::LevelFilter::Debug,
        5 => log::LevelFilter::Trace,
        _ => return Err(invalid(format!("log level {level} is not 0 to 5"))),
    };
    let Some(callback) = callback else {
        log::set_max_level(log::LevelFilter::Off);
        *LOG.write().unwrap_or_else(PoisonError::into_inner) = None;
        return Ok(());
    };
    let mut installed = INSTALLED.lock().unwrap_or_else(PoisonError::into_inner);
    if !*installed.get_or_insert_with(|| log::set_logger(&LOGGER).is_ok()) {
        return Err(tagged(
            "unsupported",
            None,
            "another logger is installed in this process",
        ));
    }
    *LOG.write().unwrap_or_else(PoisonError::into_inner) = Some(callback);
    log::set_max_level(filter);
    Ok(())
}
