//! The session API for Python: async read/write completions, subscriptions and connection events.
//!
//! Every Python callback here runs on the driver's callback thread and takes the GIL there (`try_attach`, so
//! nothing runs once the interpreter is shutting down). Everything that can wait for the session, the callback
//! thread or a subscription runs with the GIL released, so a callback waiting for the GIL never deadlocks a
//! thread that holds it.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use ciplink::Driver;
use ciplink::cip::TagResult;
use ciplink::session::Canceller;
use ciplink::session::{
    Changes, ConnectionCallback, ConnectionEvent, ConnectionState, SessionOptions, SessionStats,
    SubscribeOptions, Subscription,
};
use ciplink::{CommKind, Error};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

use crate::{
    IntoPy, make_py_err, pairs, sync_log_level, tag_results, with_refused, write_items,
    written_results,
};

/// Session options from the drivers' `reconnect` and `keep_alive` (seconds or None) arguments.
pub(crate) fn session_options(
    reconnect: bool,
    keep_alive: Option<f64>,
) -> PyResult<SessionOptions> {
    let keep_alive = match keep_alive {
        None => None,
        Some(s) if s.is_finite() && s > 0.0 => Some(Duration::from_secs_f64(s)),
        Some(_) => {
            return Err(PyValueError::new_err(
                "keep_alive must be a positive finite number of seconds or None",
            ));
        }
    };
    Ok(SessionOptions {
        reconnect,
        keep_alive,
        ..SessionOptions::default()
    })
}

/// `options` with the drivers' `max_queue` (most requests waiting, None: no limit), `request_deadline`
/// (seconds a request may wait in the queue, None: no limit) and `hex_dump` (log every frame as hex) arguments.
/// `max_queue` 0 is refused: no request could ever be queued, not even `open()`'s.
pub(crate) fn with_limits(
    options: SessionOptions,
    max_queue: Option<i64>,
    request_deadline: Option<f64>,
    hex_dump: bool,
) -> PyResult<SessionOptions> {
    let max_queue = match max_queue {
        None => None,
        Some(n) if n >= 1 => Some(usize::try_from(n).unwrap_or(usize::MAX)),
        Some(_) => {
            return Err(PyValueError::new_err(
                "max_queue must be a positive integer or None",
            ));
        }
    };
    let request_deadline = match request_deadline {
        None => None,
        Some(s) if s.is_finite() && s > 0.0 => Some(Duration::from_secs_f64(s)),
        Some(_) => {
            return Err(PyValueError::new_err(
                "request_deadline must be a positive finite number of seconds or None",
            ));
        }
    };
    Ok(SessionOptions {
        max_queue,
        request_deadline,
        hex_dump,
        ..options
    })
}

/// A driver's `stats()`: a dict of the [`SessionStats`] fields, times in seconds (None when there is nothing yet),
/// `last_error_time` in seconds since 1970 UTC.
pub(crate) fn stats_dict<'py>(py: Python<'py>, s: &SessionStats) -> PyResult<Bound<'py, PyDict>> {
    let secs = |d: Option<Duration>| d.map(|d| d.as_secs_f64());
    let d = PyDict::new(py);
    d.set_item("state", state_name(s.state))?;
    d.set_item("state_seconds", s.state_duration.as_secs_f64())?;
    d.set_item("requests", s.requests)?;
    d.set_item("replies", s.replies)?;
    d.set_item("errors", s.errors)?;
    d.set_item("timeouts", s.timeouts)?;
    d.set_item("rejected", s.rejected)?;
    d.set_item("reconnects", s.reconnects)?;
    d.set_item("last_reconnect_cause", s.last_reconnect_cause.as_deref())?;
    d.set_item("last_error", s.last_error.as_deref())?;
    d.set_item(
        "last_error_time",
        s.last_error_time
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs_f64()),
    )?;
    d.set_item("rtt_last", secs(s.rtt_last))?;
    d.set_item("rtt_avg", secs(s.rtt_avg))?;
    d.set_item("rtt_max", secs(s.rtt_max))?;
    d.set_item("queue_depth", s.queue_depth)?;
    d.set_item("oldest_queued", secs(s.oldest_queued))?;
    d.set_item("bytes_sent", s.bytes_sent)?;
    d.set_item("bytes_received", s.bytes_received)?;
    d.set_item("crc_errors", s.crc_errors)?;
    d.set_item("bad_frames", s.bad_frames)?;
    Ok(d)
}

pub(crate) fn subscribe_options(
    interval: f64,
    deadband: Option<f64>,
) -> PyResult<SubscribeOptions> {
    if !(interval.is_finite() && interval > 0.0) {
        return Err(PyValueError::new_err(
            "interval must be a positive finite number of seconds",
        ));
    }
    if deadband.is_some_and(|d| d.is_nan() || d < 0.0) {
        return Err(PyValueError::new_err(
            "deadband must be a number of 0 or more, or None",
        ));
    }
    Ok(SubscribeOptions {
        interval: Duration::from_secs_f64(interval),
        deadband,
    })
}

pub(crate) fn state_name(state: ConnectionState) -> &'static str {
    match state {
        ConnectionState::Closed => "closed",
        ConnectionState::Connected => "connected",
        ConnectionState::Reconnecting => "reconnecting",
    }
}

/// Calls `f(*args)` and reports an exception it raises as unraisable: a callback has no caller to raise to.
fn call_reporting<'py>(py: Python<'py>, f: &Py<PyAny>, args: impl pyo3::call::PyCallArgs<'py>) {
    if let Err(err) = f.call1(py, args) {
        err.write_unraisable(py, Some(f.bind(py)));
    }
}

/// The completion of `read_async`/`write_async`: `done(results, None)` with the Tag list, or
/// `done(None, exception)`. `written` holds a write's value objects, which its results carry as `write` does.
pub(crate) fn completion(
    done: Py<PyAny>,
    written: Option<Vec<Py<PyAny>>>,
) -> impl FnOnce(ciplink::Result<Vec<TagResult>>) + Send + 'static {
    move |result| {
        // `move`: the callable and the value objects are released with the GIL held
        Python::try_attach(move |py| {
            let args = match result {
                Ok(results) => {
                    let list = match &written {
                        Some(objects) => {
                            let bound: Vec<_> =
                                objects.iter().map(|o| o.bind(py).clone()).collect();
                            written_results(py, &results, &bound)
                        }
                        None => tag_results(py, &results),
                    };
                    match list {
                        Ok(list) => (list.into_any().unbind(), py.None()),
                        Err(err) => (py.None(), err.into_value(py).into_any()),
                    }
                }
                Err(err) => (py.None(), exception(py, &err)),
            };
            call_reporting(py, &done, args);
        });
    }
}

/// The ciplink exception instance of an error.
fn exception(py: Python<'_>, err: &Error) -> Py<PyAny> {
    match make_py_err(py, err) {
        Ok(e) | Err(e) => e.into_value(py).into_any(),
    }
}

/// A subscription callback: `f(tags)` with the changed tags as a Tag list; stores the batch's drop count.
fn changes_callback(
    f: Py<PyAny>,
    dropped: Arc<AtomicU64>,
) -> impl Fn(Changes) + Send + Sync + 'static {
    move |changes| {
        dropped.store(changes.dropped, Ordering::Relaxed);
        Python::try_attach(|py| match tag_results(py, &changes.results) {
            Ok(list) => call_reporting(py, &f, (list,)),
            Err(err) => err.write_unraisable(py, Some(f.bind(py))),
        });
    }
}

/// The connection callback: `f(event, error, attempt, delay, comm)` with `event` 'connected', 'disconnected'
/// (`error` its message) or 'reconnecting' (`attempt` from 1, `delay` in seconds, `error` why the link is down:
/// the loss for attempt 1, else the previous attempt's failure); `comm` is that error's comm kind.
pub(crate) fn connection_callback(f: Py<PyAny>) -> ConnectionCallback {
    Box::new(move |event| {
        Python::try_attach(|py| {
            let args = match event {
                ConnectionEvent::Connected => ("connected", None, None, None, None),
                ConnectionEvent::Disconnected { error } => (
                    "disconnected",
                    Some(error.to_string()),
                    None,
                    None,
                    error.comm_kind().map(CommKind::as_str),
                ),
                ConnectionEvent::Reconnecting {
                    attempt,
                    delay,
                    cause,
                } => (
                    "reconnecting",
                    Some(cause.to_string()),
                    Some(*attempt),
                    Some(delay.as_secs_f64()),
                    cause.comm_kind().map(CommKind::as_str),
                ),
            };
            call_reporting(py, &f, args);
        });
    })
}

/// A running subscription (`ciplink.Subscription`'s core). Dropping it unsubscribes.
#[pyclass(frozen, module = "ciplink._core", name = "Subscription")]
pub(crate) struct PySubscription {
    inner: Subscription,
    /// `Changes::dropped` of the last batch received.
    dropped: Arc<AtomicU64>,
}

impl PySubscription {
    pub(crate) fn new(inner: Subscription) -> Self {
        PySubscription {
            inner,
            dropped: Arc::default(),
        }
    }

    fn changes_list<'py>(
        &self,
        py: Python<'py>,
        changes: Option<Changes>,
    ) -> PyResult<Option<Bound<'py, PyList>>> {
        changes
            .map(|c| {
                self.dropped.store(c.dropped, Ordering::Relaxed);
                tag_results(py, &c.results)
            })
            .transpose()
    }
}

// Unsubscribing waits for a callback in progress, which may be waiting for the GIL: release it first.
impl Drop for PySubscription {
    fn drop(&mut self) {
        Python::try_attach(|py| py.detach(|| self.inner.close()));
    }
}

#[pymethods]
impl PySubscription {
    /// The subscribed tags, in order.
    #[getter]
    fn tags(&self) -> Vec<String> {
        self.inner.tags().to_vec()
    }

    /// The changed tags (a Tag list), waiting up to `timeout` seconds (None: until there are some); None on
    /// timeout or once the subscription has ended.
    #[pyo3(signature = (timeout=None))]
    fn recv<'py>(
        &self,
        py: Python<'py>,
        timeout: Option<f64>,
    ) -> PyResult<Option<Bound<'py, PyList>>> {
        let changes = py.detach(|| match timeout {
            None => self.inner.recv(),
            Some(s) => self
                .inner
                .recv_timeout(Duration::from_secs_f64(s.clamp(0.0, 1e9))),
        });
        self.changes_list(py, changes)
    }

    /// The pending changed tags without waiting, None if there are none.
    fn try_recv<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyList>>> {
        let changes = py.detach(|| self.inner.try_recv());
        self.changes_list(py, changes)
    }

    /// Delivers pending and later changes to `f(tags)` on the driver's callback thread instead of `recv`.
    fn on_changes(&self, py: Python<'_>, f: Py<PyAny>) {
        let callback = changes_callback(f, Arc::clone(&self.dropped));
        py.detach(|| self.inner.on_changes(callback));
    }

    /// How many changes the last batch received replaced: a tag changed again before its change was taken, so
    /// the batch has only its latest result.
    #[getter]
    fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// True once unsubscribed, or the driver was closed.
    #[getter]
    fn closed(&self) -> bool {
        self.inner.is_closed()
    }

    /// Unsubscribes; returns once a callback in progress has returned (unless called from a callback).
    fn close(&self, py: Python<'_>) {
        py.detach(|| self.inner.close());
    }
}

// ------------------------------------------------------------------------------------------------ driver calls

/// Takes back a `read_async` / `write_async` request still waiting in the driver's queue.
#[pyclass(frozen, module = "ciplink._core", name = "Canceller")]
pub(crate) struct PyCanceller(Canceller);

#[pymethods]
impl PyCanceller {
    /// True if the request was still queued: it is never sent, and its `done` gets a cancelled CommError.
    fn cancel(&self, py: Python<'_>) -> bool {
        py.detach(|| self.0.cancel())
    }
}

/// The `read` of every session driver.
pub(crate) fn read<'py, D: Driver + Sync + ?Sized>(
    py: Python<'py>,
    d: &D,
    tags: Vec<String>,
) -> PyResult<Bound<'py, PyList>> {
    sync_log_level(py);
    let results = py
        .detach(|| {
            let refs: Vec<&str> = tags.iter().map(String::as_str).collect();
            d.read(&refs)
        })
        .py()?;
    tag_results(py, &results)
}

/// The `write` of every session driver.
pub(crate) fn write<'py, D: Driver + Sync + ?Sized>(
    py: Python<'py>,
    d: &D,
    items: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyList>> {
    let (names, values, objects) = write_items(items)?;
    let (sent, refused) = pairs(&names, values);
    sync_log_level(py);
    let results = py.detach(|| d.write(&sent)).py()?;
    written_results(py, &with_refused(refused, results), &objects)
}

/// Queues a read; `done(results, error)` is called on the driver's callback thread.
pub(crate) fn read_async<D: Driver + Sync + ?Sized>(
    py: Python<'_>,
    d: &D,
    tags: Vec<String>,
    done: Py<PyAny>,
) -> PyCanceller {
    sync_log_level(py);
    let callback = completion(done, None);
    py.detach(|| {
        let refs: Vec<&str> = tags.iter().map(String::as_str).collect();
        let handle = d.read_async(&refs);
        let canceller = handle.canceller();
        handle.on_complete(callback);
        PyCanceller(canceller)
    })
}

/// Queues a write; `done(results, error)` is called on the driver's callback thread.
pub(crate) fn write_async<D: Driver + Sync + ?Sized>(
    py: Python<'_>,
    d: &D,
    items: &Bound<'_, PyAny>,
    done: Py<PyAny>,
) -> PyResult<PyCanceller> {
    let (names, values, objects) = write_items(items)?;
    let (sent, refused) = pairs(&names, values);
    let callback = completion(done, Some(objects.into_iter().map(Bound::unbind).collect()));
    let callback = move |result: ciplink::Result<Vec<TagResult>>| {
        callback(result.map(|results| with_refused(refused, results)));
    };
    sync_log_level(py);
    Ok(py.detach(|| {
        let handle = d.write_async(&sent);
        let canceller = handle.canceller();
        handle.on_complete(callback);
        PyCanceller(canceller)
    }))
}

/// The `subscribe` of every session driver.
pub(crate) fn subscribe<D: Driver + Sync + ?Sized>(
    py: Python<'_>,
    d: &D,
    tags: Vec<String>,
    interval: f64,
    deadband: Option<f64>,
) -> PyResult<PySubscription> {
    let options = subscribe_options(interval, deadband)?;
    let sub = py
        .detach(|| {
            let refs: Vec<&str> = tags.iter().map(String::as_str).collect();
            d.subscribe(&refs, options)
        })
        .py()?;
    Ok(PySubscription::new(sub))
}
