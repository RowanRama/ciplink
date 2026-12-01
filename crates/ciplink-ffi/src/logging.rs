//! The core's log records (the Rust `log` facade) passed to a C callback: [`ciplink_set_log_callback`].

use super::*;
use std::cell::Cell;
use std::sync::{OnceLock, PoisonError, RwLock};

/// A log level of [`ciplink_set_log_callback`], from least to most verbose.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CiplinkLogLevel {
    /// Nothing (as a setting); never passed to the callback.
    Off = 0,
    /// Failures.
    Error = 1,
    /// Something went wrong and was handled: a lost link, a failed reconnect attempt, a full queue.
    Warn = 2,
    /// Connections opened and closed, connection state changes.
    Info = 3,
    /// Details of each request; with the session option `hex_dump`, every frame as hex (target `ciplink::traffic`).
    Debug = 4,
    /// The most verbose: every packet.
    Trace = 5,
}

/// Called with each log record at or above the level set by [`ciplink_set_log_callback`]: its level, its target
/// (the Rust module, e.g. `ciplink::session`, or `ciplink::traffic` for the hex dump) and its message, both valid
/// only during the call.
///
/// It runs on the library thread that logs (a session thread, the callback thread, the caller's thread), possibly
/// on several threads at once, sometimes while the library holds a driver's lock. It must not unwind and must not
/// call into the library: not [`ciplink_set_log_callback`] and no driver function (that can deadlock). Copy the
/// record and hand it to another thread for anything more. A record logged by the library while it runs on the
/// same thread is dropped.
pub type CiplinkLogCallback = Option<
    unsafe extern "C" fn(
        user: *mut c_void,
        level: CiplinkLogLevel,
        target: *const c_char,
        message: *const c_char,
    ),
>;

type LogFn = unsafe extern "C" fn(*mut c_void, CiplinkLogLevel, *const c_char, *const c_char);

struct Sink {
    callback: LogFn,
    user: *mut c_void,
}

// SAFETY: the contract of ciplink_set_log_callback says `user` is usable from any thread; the library only passes
// it back.
unsafe impl Send for Sink {}
// SAFETY: as above.
unsafe impl Sync for Sink {}

/// The callback; a record holds the read lock while the callback runs, so replacing it waits for running calls.
static SINK: RwLock<Option<Sink>> = RwLock::new(None);

/// Whether this library's logger is the process's `log` logger (None until the first callback is set).
static INSTALLED: OnceLock<bool> = OnceLock::new();

thread_local! {
    /// True while this thread runs the callback.
    static IN_CALLBACK: Cell<bool> = const { Cell::new(false) };
}

struct CallbackLogger;

impl log::Log for CallbackLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) || IN_CALLBACK.with(Cell::get) {
            return;
        }
        let level = match record.level() {
            log::Level::Error => CiplinkLogLevel::Error,
            log::Level::Warn => CiplinkLogLevel::Warn,
            log::Level::Info => CiplinkLogLevel::Info,
            log::Level::Debug => CiplinkLogLevel::Debug,
            log::Level::Trace => CiplinkLogLevel::Trace,
        };
        let target = session::c_text(record.target());
        let message = session::c_text(&record.args().to_string());
        let sink = SINK.read().unwrap_or_else(PoisonError::into_inner);
        if let Some(sink) = sink.as_ref() {
            IN_CALLBACK.with(|c| c.set(true));
            // SAFETY: the caller of ciplink_set_log_callback passes a callback taking `user` and two strings valid
            // during the call.
            unsafe { (sink.callback)(sink.user, level, target.as_ptr(), message.as_ptr()) };
            IN_CALLBACK.with(|c| c.set(false));
        }
    }

    fn flush(&self) {}
}

static LOGGER: CallbackLogger = CallbackLogger;

/// Routes the library's log to `callback` (see [`CiplinkLogCallback`]): every record at `level` or more severe
/// (a [`CiplinkLogLevel`] value; [`CiplinkLogLevel::Off`] passes nothing). A NULL `callback` turns logging off.
/// Once this returns the old callback is not running and will not be called again, so its `user` can be freed.
/// The setting is for the whole process, every driver included.
///
/// This is how C, C++ and C# see the log, the hex dump of the session option `hex_dump` included (level
/// [`CiplinkLogLevel::Debug`], target `ciplink::traffic`). The library installs itself as the process's Rust `log`
/// logger the first time a callback is set: [`CiplinkStatus::Unsupported`] if another one is installed already
/// (a Rust host program with its own logger). [`CiplinkStatus::InvalidArgument`] for a level outside 0 to 5, or
/// when called from the log callback.
///
/// # Safety
/// `callback` is NULL or does not unwind; `user` is whatever it expects, usable from any thread until the callback
/// is replaced.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_set_log_callback(
    callback: CiplinkLogCallback,
    user: *mut c_void,
    level: i32,
) -> CiplinkStatus {
    guard(None, || {
        if IN_CALLBACK.with(Cell::get) {
            return Err(FfiError::Invalid(
                "ciplink_set_log_callback cannot be called from the log callback".into(),
            ));
        }
        let filter = match level {
            0 => log::LevelFilter::Off,
            1 => log::LevelFilter::Error,
            2 => log::LevelFilter::Warn,
            3 => log::LevelFilter::Info,
            4 => log::LevelFilter::Debug,
            5 => log::LevelFilter::Trace,
            _ => {
                return Err(FfiError::Invalid(format!(
                    "log level {level} is not 0 to 5"
                )));
            }
        };
        let Some(callback) = callback else {
            if INSTALLED.get() == Some(&true) {
                log::set_max_level(log::LevelFilter::Off);
                *SINK.write().unwrap_or_else(PoisonError::into_inner) = None;
            }
            return Ok(());
        };
        if !*INSTALLED.get_or_init(|| log::set_logger(&LOGGER).is_ok()) {
            return Err(FfiError::Status(
                CiplinkStatus::Unsupported,
                "another logger is installed in this process".into(),
            ));
        }
        *SINK.write().unwrap_or_else(PoisonError::into_inner) = Some(Sink { callback, user });
        log::set_max_level(filter);
        Ok(())
    })
}
