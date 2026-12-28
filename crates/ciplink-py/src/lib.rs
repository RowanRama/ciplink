//! `ciplink._core`: the Python extension module over the ciplink Rust core.
//!
//! A thin layer: the classes here hold the Rust drivers, convert values and results to Python objects, release
//! the GIL around every call that may touch the network or the driver lock, and raise the exception classes of
//! the pure-Python `ciplink.exceptions` module.  The `ciplink` package wraps these classes in its public API.

mod adapter;
mod defs;
mod modbus;
mod opcua;
mod s7;
mod s7plus;
mod server;
mod session;

use ciplink::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ciplink::browse::{Node, PortInfo};
use ciplink::cip::{CipDriver, CipOptions, GenericMessage, RoutePath, TagResult};
use ciplink::epath::LogicalValue;
use ciplink::logix::auth::LogixMetadataCredentials;
use ciplink::logix::descriptions::DEFAULT_LANGUAGE;
use ciplink::logix::driver::{LogixDriver, LogixOptions};
use ciplink::logix::metadata::TextEncoding;
use ciplink::logix::trend::{Trend, TrendOptions};
use ciplink::slc::driver::SlcDriver;
use ciplink::transport::{Connector, Transport, tcp_connector};
use ciplink::{CommKind, Error, ErrorKind, TagError, Value};
use defs::DefsCache;
use indexmap::IndexMap;
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::sync::{MutexExt, PyOnceLock};
use pyo3::types::{PyBool, PyBytes, PyDict, PyFloat, PyInt, PyList, PyString, PyTuple};
use session::PySubscription;

// ------------------------------------------------------------------------------------------------ errors

/// The ciplink exception class of an error, with its message (a `TagError` when the error is classified).
fn to_py_err(err: Error) -> PyErr {
    Python::attach(|py| match make_py_err(py, &err) {
        Ok(e) => e,
        Err(e) => e,
    })
}

fn make_py_err(py: Python<'_>, err: &Error) -> PyResult<PyErr> {
    let module = py.import("ciplink.exceptions")?;
    let class = match err {
        Error::Comm { .. } => "CommError",
        Error::Data(_) => "DataError",
        Error::BufferEmpty => "BufferEmptyError",
        Error::Response { .. } => "ResponseError",
        Error::Request { .. } => "RequestError",
    };
    let message: Py<PyAny> = match err {
        Error::Response {
            message,
            kind: Some(kind),
            status,
            ext,
        } => tag_error(py, message, kind.as_str(), *status, *ext, None)?.unbind(),
        Error::Request {
            message,
            kind: Some(kind),
        } => tag_error(py, message, kind.as_str(), None, None, None)?.unbind(),
        other => PyString::new(py, &other.to_string()).into_any().unbind(),
    };
    let instance = module.getattr(class)?.call1((message,))?;
    if let Error::Comm { kind, .. } = err {
        instance.setattr(pyo3::intern!(py, "comm_kind"), kind.as_str())?;
    }
    Ok(PyErr::from_value(instance))
}

trait IntoPy<T> {
    fn py(self) -> PyResult<T>;
}

impl<T> IntoPy<T> for ciplink::Result<T> {
    fn py(self) -> PyResult<T> {
        self.map_err(to_py_err)
    }
}

// ------------------------------------------------------------------------------------------------ controller info

/// The reference driver's `info` dict: the identity keys, `keyswitch`, `name`, `programs`, `tasks` and `modules`, each
/// only when known, in that order.
fn controller_info<'py>(
    py: Python<'py>,
    info: &ciplink::logix::driver::ControllerInfo,
) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    if let Some(id) = &info.identity {
        d.set_item("vendor", &id.vendor)?;
        d.set_item("product_type", &id.product_type)?;
        d.set_item("product_code", id.product_code)?;
        let revision = PyDict::new(py);
        revision.set_item("major", id.revision.major)?;
        revision.set_item("minor", id.revision.minor)?;
        d.set_item("revision", revision)?;
        d.set_item("status", PyBytes::new(py, &id.status))?;
        d.set_item("serial", &id.serial)?;
        d.set_item("product_name", &id.product_name)?;
    }
    if let Some(keyswitch) = &info.keyswitch {
        d.set_item("keyswitch", keyswitch)?;
    }
    if let Some(name) = &info.name {
        d.set_item("name", name)?;
    }
    if let Some(programs) = &info.programs {
        let p = PyDict::new(py);
        for (name, program) in programs {
            let entry = PyDict::new(py);
            entry.set_item("instance_id", program.instance_id)?;
            entry.set_item("routines", &program.routines)?;
            p.set_item(name, entry)?;
        }
        d.set_item("programs", p)?;
    }
    if let Some(tasks) = &info.tasks {
        let t = PyDict::new(py);
        for (name, id) in tasks {
            let entry = PyDict::new(py);
            entry.set_item("instance_id", id)?;
            t.set_item(name, entry)?;
        }
        d.set_item("tasks", t)?;
    }
    if let Some(modules) = &info.modules {
        let m = PyDict::new(py);
        for (name, module) in modules {
            let entry = PyDict::new(py);
            let slots = PyDict::new(py);
            for (slot, types) in &module.slots {
                let types_dict = PyDict::new(py);
                types_dict.set_item("types", types)?;
                slots.set_item(slot, types_dict)?;
            }
            entry.set_item("slots", slots)?;
            for (k, v) in &module.lists {
                entry.set_item(k, v)?;
            }
            m.set_item(name, entry)?;
        }
        d.set_item("modules", m)?;
    }
    Ok(d)
}

// ------------------------------------------------------------------------------------------------ cached classes

static TAG_CLASS: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static TAG_ERROR_CLASS: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static TUPLE_NEW: PyOnceLock<Py<PyAny>> = PyOnceLock::new();

fn cached<'py>(
    py: Python<'py>,
    cell: &'static PyOnceLock<Py<PyAny>>,
    module: &str,
    name: &str,
) -> PyResult<Bound<'py, PyAny>> {
    cell.get_or_try_init(py, || Ok(py.import(module)?.getattr(name)?.unbind()))
        .map(|obj| obj.bind(py).clone())
}

fn tag_error<'py>(
    py: Python<'py>,
    message: &str,
    kind: &str,
    status: Option<u8>,
    ext: Option<u16>,
    comm: Option<CommKind>,
) -> PyResult<Bound<'py, PyAny>> {
    cached(py, &TAG_ERROR_CLASS, "ciplink.tag", "TagError")?.call1((
        message,
        kind,
        status,
        ext,
        comm.map(CommKind::as_str),
    ))
}

/// A `ciplink.tag.Tag`, built with `tuple.__new__` (a C call) instead of the NamedTuple's Python `__new__`.
fn tag_result<'py>(py: Python<'py>, result: &TagResult) -> PyResult<Bound<'py, PyAny>> {
    tag_result_as(py, result, None)
}

/// A `Tag` whose value, if it has one, is `written` (a write's result carries the caller's value object).
fn tag_result_as<'py>(
    py: Python<'py>,
    result: &TagResult,
    written: Option<&Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let class = cached(py, &TAG_CLASS, "ciplink.tag", "Tag")?;
    let new = TUPLE_NEW.get_or_try_init(py, || {
        Ok::<_, PyErr>(
            py.import("builtins")?
                .getattr("tuple")?
                .getattr("__new__")?
                .unbind(),
        )
    })?;
    let value = match (&result.value, written) {
        (Some(_), Some(obj)) => obj.clone(),
        (Some(v), None) => value_to_py(py, v)?,
        (None, _) => py.None().into_bound(py),
    };
    let error = match &result.error {
        Some(e) => tag_error(py, &e.message, e.kind.as_str(), e.status, e.ext, e.comm)?,
        None => py.None().into_bound(py),
    };
    let items = PyTuple::new(
        py,
        [
            PyString::new(py, &result.tag).into_any(),
            value,
            result.data_type.as_deref().into_pyobject(py)?.into_any(),
            error,
        ],
    )?;
    new.bind(py).call1((class, items))
}

fn tag_results<'py>(py: Python<'py>, results: &[TagResult]) -> PyResult<Bound<'py, PyList>> {
    let items = results
        .iter()
        .map(|r| tag_result(py, r))
        .collect::<PyResult<Vec<_>>>()?;
    PyList::new(py, items)
}

fn written_results<'py>(
    py: Python<'py>,
    results: &[TagResult],
    written: &[Bound<'py, PyAny>],
) -> PyResult<Bound<'py, PyList>> {
    let items = results
        .iter()
        .enumerate()
        .map(|(i, r)| tag_result_as(py, r, written.get(i)))
        .collect::<PyResult<Vec<_>>>()?;
    PyList::new(py, items)
}

// ------------------------------------------------------------------------------------------------ values

fn value_to_py<'py>(py: Python<'py>, value: &Value) -> PyResult<Bound<'py, PyAny>> {
    Ok(match value {
        Value::Bool(b) => PyBool::new(py, *b).to_owned().into_any(),
        Value::SInt(v) => v.into_pyobject(py)?.into_any(),
        Value::Int(v) => v.into_pyobject(py)?.into_any(),
        Value::DInt(v) => v.into_pyobject(py)?.into_any(),
        Value::LInt(v) => v.into_pyobject(py)?.into_any(),
        Value::USInt(v) => v.into_pyobject(py)?.into_any(),
        Value::UInt(v) => v.into_pyobject(py)?.into_any(),
        Value::UDInt(v) => v.into_pyobject(py)?.into_any(),
        Value::ULInt(v) => v.into_pyobject(py)?.into_any(),
        Value::Real(v) => PyFloat::new(py, f64::from(*v)).into_any(),
        Value::LReal(v) => PyFloat::new(py, *v).into_any(),
        Value::String(s) => PyString::new(py, s).into_any(),
        Value::Bytes(b) => PyBytes::new(py, b).into_any(),
        Value::Array(items) => {
            let items = items
                .iter()
                .map(|v| value_to_py(py, v))
                .collect::<PyResult<Vec<_>>>()?;
            PyList::new(py, items)?.into_any()
        }
        Value::Struct(map) => {
            let dict = PyDict::new(py);
            for (k, v) in map {
                dict.set_item(k, value_to_py(py, v)?)?;
            }
            dict.into_any()
        }
    })
}

/// A write value: bool, int, float, str, bytes, a list/tuple of values or a dict of member values.
fn value_from_py(obj: &Bound<'_, PyAny>) -> PyResult<Value> {
    if let Ok(b) = obj.cast::<PyBool>() {
        return Ok(Value::Bool(b.is_true()));
    }
    if obj.is_instance_of::<PyInt>() {
        if let Ok(v) = obj.extract::<i64>() {
            return Ok(Value::LInt(v));
        }
        if let Ok(v) = obj.extract::<u64>() {
            return Ok(Value::ULInt(v));
        }
        // beyond 64 bits nothing fits: let the core reject it as a float out of range of the type
        return Ok(Value::LReal(obj.extract::<f64>().unwrap_or(f64::INFINITY)));
    }
    if obj.is_instance_of::<PyFloat>() {
        return Ok(Value::LReal(obj.extract::<f64>()?));
    }
    if let Ok(s) = obj.cast::<PyString>() {
        return Ok(Value::String(s.to_cow()?.into_owned()));
    }
    if let Ok(b) = obj.cast::<PyBytes>() {
        return Ok(Value::Bytes(b.as_bytes().to_vec()));
    }
    if let Ok(d) = obj.cast::<PyDict>() {
        let mut map = IndexMap::with_capacity(d.len());
        for (k, v) in d.iter() {
            map.insert(k.str()?.to_cow()?.into_owned(), value_from_py(&v)?);
        }
        return Ok(Value::Struct(map));
    }
    if obj.is_instance_of::<PyList>() || obj.is_instance_of::<PyTuple>() {
        let mut items = Vec::with_capacity(obj.len()?);
        for item in obj.try_iter()? {
            items.push(value_from_py(&item?)?);
        }
        return Ok(Value::Array(items));
    }
    if let Ok(b) = obj.extract::<Vec<u8>>() {
        return Ok(Value::Bytes(b)); // bytearray
    }
    Err(PyTypeError::new_err(format!(
        "unsupported value type: {}",
        obj.get_type().name()?
    )))
}

// ------------------------------------------------------------------------------------------------ logging

/// Forwards the core's `log` records to Python's `logging`, under the reference driver's logger names; the other
/// modules under `ciplink.<module>` (`ciplink.s7plus`, `ciplink.session`), and the libraries the core uses under
/// their own names (`ciplink.tls` for rustls), so they can be filtered apart. All are below `ciplink`.
struct PyLogger;

fn logger_name(target: &str) -> std::borrow::Cow<'static, str> {
    let name = if target == "ciplink::traffic" {
        "ciplink.traffic" // the hex dump of `hex_dump=True`
    } else if target.starts_with("ciplink::logix") {
        "ciplink.logix_driver.LogixDriver"
    } else if target.starts_with("ciplink::slc") {
        "ciplink.slc_driver.SLCDriver"
    } else if target.starts_with("ciplink::cip") || target.starts_with("ciplink::transport") {
        "ciplink.cip_driver.CIPDriver"
    } else if target.starts_with("ciplink_server") {
        "ciplink.server"
    } else if let Some(module) = target.strip_prefix("ciplink::") {
        let module = module.split("::").next().unwrap_or(module);
        return format!("ciplink.{module}").into();
    } else if target == "ciplink" {
        "ciplink"
    } else if target.starts_with("rustls") {
        "ciplink.tls"
    } else {
        "ciplink.deps" // any other library's records
    };
    name.into()
}

fn py_level(level: log::Level) -> u8 {
    match level {
        log::Level::Error => 40,
        log::Level::Warn => 30,
        log::Level::Info => 20,
        log::Level::Debug => 10,
        log::Level::Trace => 5, // LOG_VERBOSE
    }
}

impl log::Log for PyLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        Python::attach(|py| {
            let level = py_level(record.level());
            let result = (|| -> PyResult<()> {
                let logger = cached(py, &LOGGING, "logging", "getLogger")?
                    .call1((logger_name(record.target()),))?;
                // the level was only checked against `ciplink`'s: `ciplink.tls` is quieter by default, and its
                // handshake dumps are not even formatted then
                if !logger.call_method1("isEnabledFor", (level,))?.is_truthy()? {
                    return Ok(());
                }
                let message = record.args().to_string();
                logger.call_method1("log", (level, "%s", message))?;
                Ok(())
            })();
            if let Err(err) = result {
                err.print(py);
            }
        });
    }

    fn flush(&self) {}
}

static LOGGING: PyOnceLock<Py<PyAny>> = PyOnceLock::new();

/// Sets the core's log level from the effective level of the `ciplink` logger, so disabled records cost
/// nothing (no GIL, no formatting).  Called on the way into every driver call.
fn sync_log_level(py: Python<'_>) {
    let level = cached(py, &LOGGING, "logging", "getLogger")
        .and_then(|get| get.call1(("ciplink",)))
        .and_then(|logger| logger.call_method0("getEffectiveLevel"))
        .and_then(|level| level.extract::<i64>())
        .unwrap_or(30);
    let filter = match level {
        ..=5 => log::LevelFilter::Trace,
        6..=10 => log::LevelFilter::Debug,
        11..=20 => log::LevelFilter::Info,
        21..=30 => log::LevelFilter::Warn,
        31..=40 => log::LevelFilter::Error,
        _ => log::LevelFilter::Off,
    };
    log::set_max_level(filter);
}

// ------------------------------------------------------------------------------------------------ options

fn timeout(seconds: Option<f64>) -> PyResult<Option<Duration>> {
    match seconds {
        None => Ok(None),
        Some(s) if s.is_finite() && s > 0.0 => Ok(Some(Duration::from_secs_f64(s))),
        Some(_) => Err(PyValueError::new_err(
            "socket_timeout must be a positive finite number or None",
        )),
    }
}

fn connection_size(size: i64) -> PyResult<u16> {
    match u16::try_from(size) {
        Ok(s) if s >= 1 => Ok(s),
        _ => Err(PyValueError::new_err(
            "connection_size must be an integer between 1 and 65535",
        )),
    }
}

fn cip_options(socket_timeout: Option<f64>, size: i64) -> PyResult<CipOptions> {
    Ok(CipOptions {
        socket_timeout: timeout(socket_timeout)?,
        connection_size: connection_size(size)?,
    })
}

fn logical(obj: &Bound<'_, PyAny>, what: &str) -> PyResult<LogicalValue> {
    if let Ok(b) = obj.cast::<PyBytes>() {
        return Ok(LogicalValue::Raw(b.as_bytes().to_vec()));
    }
    obj.extract::<i64>()
        .map(LogicalValue::Int)
        .map_err(|_| PyTypeError::new_err(format!("{what} must be an int or bytes")))
}

fn service_code(obj: &Bound<'_, PyAny>) -> PyResult<u8> {
    if let Ok(b) = obj.cast::<PyBytes>()
        && let [code] = b.as_bytes()
    {
        return Ok(*code);
    }
    obj.extract::<u8>()
        .map_err(|_| PyValueError::new_err("service must be a single byte"))
}

/// A generic message from the Python arguments.  `route_path`: True (current path), None/False (none), a
/// path string or encoded bytes (the Python layer encodes segment lists).
#[allow(clippy::too_many_arguments)]
fn generic(
    service: &Bound<'_, PyAny>,
    class_code: &Bound<'_, PyAny>,
    instance: &Bound<'_, PyAny>,
    attribute: &Bound<'_, PyAny>,
    request_data: &[u8],
    name: &str,
    connected: bool,
    unconnected_send: bool,
    route_path: &Bound<'_, PyAny>,
) -> PyResult<GenericMessage> {
    let attribute = if attribute.is_none()
        || attribute
            .cast::<PyBytes>()
            .is_ok_and(|b| b.as_bytes().is_empty())
    {
        None
    } else {
        match logical(attribute, "attribute")? {
            LogicalValue::Int(0) => None,
            other => Some(other),
        }
    };
    let route_path = if let Ok(b) = route_path.cast::<PyBool>() {
        if b.is_true() {
            RoutePath::Current
        } else {
            RoutePath::None
        }
    } else if route_path.is_none() {
        RoutePath::None
    } else if let Ok(s) = route_path.cast::<PyString>() {
        RoutePath::Text(s.to_cow()?.into_owned())
    } else if let Ok(b) = route_path.cast::<PyBytes>() {
        RoutePath::Encoded(b.as_bytes().to_vec())
    } else {
        return Err(PyTypeError::new_err(
            "route_path must be True, False, None, a str or bytes",
        ));
    };
    Ok(GenericMessage {
        service: service_code(service)?,
        class_code: logical(class_code, "class_code")?,
        instance: logical(instance, "instance")?,
        attribute,
        request_data: request_data.to_vec(),
        name: name.to_owned(),
        connected,
        unconnected_send,
        route_path,
    })
}

/// A generic message's reply as `(raw, data, error)`: the raw reply frame (None if nothing came back), the reply
/// data after the status (None if it had none) and the error text (None on success). Python decodes `data` with
/// the message's data type.
fn generic_reply<'py>(
    py: Python<'py>,
    reply: ciplink::cip::GenericReply,
) -> PyResult<Bound<'py, PyAny>> {
    let raw = reply.reply.raw.map(|raw| PyBytes::new(py, &raw));
    let data = reply.reply.data.map(|data| PyBytes::new(py, &data));
    let error = reply.tag.error.map(|err| err.message);
    Ok((raw, data, error).into_pyobject(py)?.into_any())
}

fn identity<'py>(
    py: Python<'py>,
    id: Option<ciplink::identity::ListIdentity>,
) -> PyResult<Bound<'py, PyAny>> {
    match id {
        Some(id) => value_to_py(py, &id.to_value()),
        None => Ok(PyDict::new(py).into_any()),
    }
}

fn ports_py(py: Python<'_>, ports: Vec<PortInfo>) -> PyResult<Py<PyList>> {
    let items = ports
        .iter()
        .map(|p| {
            let dict = PyDict::new(py);
            dict.set_item("number", p.number)?;
            dict.set_item("type", p.port_type)?;
            dict.set_item("type_name", p.type_name())?;
            dict.set_item("name", &p.name)?;
            dict.set_item("address", &p.address)?;
            dict.set_item("ip", p.ip.map(|(ip, _)| ip.to_string()))?;
            dict.set_item("netmask", p.ip.map(|(_, mask)| mask.to_string()))?;
            dict.set_item("nodes", p.nodes())?;
            Ok(dict)
        })
        .collect::<PyResult<Vec<_>>>()?;
    Ok(PyList::new(py, items)?.unbind())
}

fn nodes_py(py: Python<'_>, nodes: Vec<Node>) -> PyResult<Py<PyList>> {
    let items = nodes
        .iter()
        .map(|n| {
            let dict = PyDict::new(py);
            dict.set_item("route", &n.route)?;
            dict.set_item("address", &n.address)?;
            match &n.identity {
                Some(id) => dict.set_item("identity", value_to_py(py, &id.to_value())?)?,
                None => dict.set_item("identity", py.None())?,
            }
            dict.set_item("error", &n.error)?;
            match &n.app {
                Some(app) => dict.set_item("app", value_to_py(py, &app.to_value())?)?,
                None => dict.set_item("app", py.None())?,
            }
            Ok(dict)
        })
        .collect::<PyResult<Vec<_>>>()?;
    Ok(PyList::new(py, items)?.unbind())
}

/// A scan's `found` callback over a Python callable: each node as a dict; a falsy result other than None, or
/// an exception (raised by [`finish`](NodeCallback::finish)), stops the scan.
struct NodeCallback {
    call: Box<dyn FnMut(Node) -> bool + Send>,
    error: Arc<Mutex<Option<PyErr>>>,
}

impl NodeCallback {
    fn finish(self) -> PyResult<()> {
        match self
            .error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }
}

fn node_callback(found: Py<PyAny>) -> NodeCallback {
    let error = Arc::new(Mutex::new(None));
    let errors = Arc::clone(&error);
    let call = Box::new(move |node: Node| {
        Python::attach(|py| {
            let result = nodes_py(py, vec![node])
                .and_then(|list| list.bind(py).get_item(0))
                .and_then(|dict| found.call1(py, (dict,)))
                .and_then(|r| Ok(r.is_none(py) || r.is_truthy(py)?));
            result.unwrap_or_else(|err| {
                *errors.lock().unwrap_or_else(PoisonError::into_inner) = Some(err);
                false
            })
        })
    });
    NodeCallback { call, error }
}

fn discover_py(py: Python<'_>, broadcast: &str) -> PyResult<Py<PyList>> {
    sync_log_level(py);
    let devices = py.detach(|| CipDriver::discover(broadcast));
    let items = devices
        .iter()
        .map(|d| value_to_py(py, &d.to_value()))
        .collect::<PyResult<Vec<_>>>()?;
    Ok(PyList::new(py, items)?.unbind())
}

fn bytes_result(py: Python<'_>, raw: ciplink::Result<Vec<u8>>) -> PyResult<Py<PyBytes>> {
    Ok(PyBytes::new(py, &raw.py()?).unbind())
}

// ------------------------------------------------------------------------------------------------ CIPDriver

/// The generic CIP driver (`ciplink.CIPDriver`'s core).
#[pyclass(frozen, module = "ciplink._core", name = "CIPDriver")]
struct PyCipDriver {
    inner: CipDriver,
}

#[pymethods]
impl PyCipDriver {
    #[new]
    #[pyo3(signature = (path, socket_timeout=Some(5.0), connection_size=4000))]
    fn new(path: &str, socket_timeout: Option<f64>, connection_size: i64) -> PyResult<Self> {
        Ok(PyCipDriver {
            inner: CipDriver::new(path, cip_options(socket_timeout, connection_size)?).py()?,
        })
    }

    fn open(&self, py: Python<'_>) -> PyResult<bool> {
        sync_log_level(py);
        py.detach(|| self.inner.open()).py()
    }

    fn close(&self, py: Python<'_>) -> PyResult<()> {
        sync_log_level(py);
        py.detach(|| self.inner.close()).py()
    }

    #[getter]
    fn connected(&self, py: Python<'_>) -> bool {
        py.detach(|| self.inner.connected())
    }

    #[getter]
    fn target_connected(&self, py: Python<'_>) -> bool {
        py.detach(|| self.inner.lock().target_connected())
    }

    #[getter]
    fn get_connection_size(&self, py: Python<'_>) -> u16 {
        py.detach(|| self.inner.connection_size())
    }

    fn set_connection_size(&self, py: Python<'_>, size: i64) -> PyResult<()> {
        let size = connection_size(size)?;
        py.detach(|| self.inner.set_connection_size(size)).py()
    }

    #[getter]
    fn get_socket_timeout(&self, py: Python<'_>) -> Option<f64> {
        py.detach(|| self.inner.socket_timeout())
            .map(|d| d.as_secs_f64())
    }

    fn set_socket_timeout(&self, py: Python<'_>, seconds: Option<f64>) -> PyResult<()> {
        let t = timeout(seconds)?;
        py.detach(|| self.inner.set_socket_timeout(t)).py()
    }

    #[allow(clippy::too_many_arguments)]
    fn generic_message<'py>(
        &self,
        py: Python<'py>,
        service: &Bound<'py, PyAny>,
        class_code: &Bound<'py, PyAny>,
        instance: &Bound<'py, PyAny>,
        attribute: &Bound<'py, PyAny>,
        request_data: Vec<u8>,
        name: &str,
        connected: bool,
        unconnected_send: bool,
        route_path: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let msg = generic(
            service,
            class_code,
            instance,
            attribute,
            &request_data,
            name,
            connected,
            unconnected_send,
            route_path,
        )?;
        sync_log_level(py);
        let reply = py.detach(|| self.inner.generic_message(&msg)).py()?;
        generic_reply(py, reply)
    }

    /// Sends a connected CIP message (without sequence count) with the next sequence count; the raw reply.
    fn send_connected(&self, py: Python<'_>, message: Vec<u8>) -> PyResult<Py<PyBytes>> {
        let raw = py.detach(|| self.inner.send_connected_raw(&message));
        bytes_result(py, raw)
    }

    /// Sends an unconnected CIP message; the raw reply.
    fn send_unconnected(&self, py: Python<'_>, message: Vec<u8>) -> PyResult<Py<PyBytes>> {
        let raw = py.detach(|| self.inner.send_unconnected_raw(&message));
        bytes_result(py, raw)
    }

    fn get_module_info<'py>(&self, py: Python<'py>, slot: i64) -> PyResult<Bound<'py, PyAny>> {
        sync_log_level(py);
        let id = py.detach(|| self.inner.get_module_info(slot)).py()?;
        value_to_py(py, &id.to_value())
    }

    #[pyo3(signature = (route=""))]
    fn get_identity<'py>(&self, py: Python<'py>, route: &str) -> PyResult<Bound<'py, PyAny>> {
        sync_log_level(py);
        let id = py.detach(|| self.inner.identity_at(route)).py()?;
        value_to_py(py, &id.to_value())
    }

    #[pyo3(signature = (route=""))]
    fn get_app<'py>(&self, py: Python<'py>, route: &str) -> PyResult<Option<Bound<'py, PyAny>>> {
        sync_log_level(py);
        let app = py.detach(|| self.inner.app_at(route)).py()?;
        app.map(|app| value_to_py(py, &app.to_value())).transpose()
    }

    #[pyo3(signature = (route=""))]
    fn get_ports(&self, py: Python<'_>, route: &str) -> PyResult<Py<PyList>> {
        sync_log_level(py);
        let ports = py.detach(|| self.inner.ports_at(route)).py()?;
        ports_py(py, ports)
    }

    #[pyo3(signature = (route, port, nodes=None, workers=16))]
    fn browse_port(
        &self,
        py: Python<'_>,
        route: &str,
        port: u16,
        nodes: Option<Vec<String>>,
        workers: usize,
    ) -> PyResult<Py<PyList>> {
        sync_log_level(py);
        let nodes = py
            .detach(|| {
                self.inner
                    .browse_port(route, port, nodes.as_deref(), workers)
            })
            .py()?;
        nodes_py(py, nodes)
    }

    #[pyo3(signature = (route, port, nodes, workers, found))]
    fn scan_port(
        &self,
        py: Python<'_>,
        route: &str,
        port: u16,
        nodes: Option<Vec<String>>,
        workers: usize,
        found: Py<PyAny>,
    ) -> PyResult<()> {
        sync_log_level(py);
        let mut callback = node_callback(found);
        py.detach(|| {
            self.inner
                .scan_port(route, port, nodes.as_deref(), workers, &mut callback.call)
        })
        .py()?;
        callback.finish()
    }

    #[staticmethod]
    fn list_identity<'py>(py: Python<'py>, path: &str) -> PyResult<Bound<'py, PyAny>> {
        sync_log_level(py);
        let id = py.detach(|| CipDriver::list_identity(path)).py()?;
        identity(py, id)
    }

    #[staticmethod]
    fn discover(py: Python<'_>, broadcast: &str) -> PyResult<Py<PyList>> {
        discover_py(py, broadcast)
    }
}

// ------------------------------------------------------------------------------------------------ SLCDriver

/// The SLC 500 / MicroLogix driver (`ciplink.SLCDriver`'s core).
#[pyclass(frozen, module = "ciplink._core", name = "SLCDriver")]
struct PySlcDriver {
    inner: SlcDriver,
}

// PyO3 drops a driver with the GIL held, and stopping its session joins threads that may be waiting for the
// GIL (a log record or a send hook on the session thread): release it first. The field's own drop then has
// nothing left to join.
impl Drop for PySlcDriver {
    fn drop(&mut self) {
        Python::attach(|py| py.detach(|| self.inner.stop()));
    }
}

impl Drop for PyLogixDriver {
    fn drop(&mut self) {
        Python::attach(|py| py.detach(|| self.inner.stop()));
    }
}

/// The (tag, value) pairs of a write, as names, values and the value objects. A value no tag can take (None, an
/// object) is that tag's `bad_value` error, as a value that doesn't fit its tag is, so the other tags are still
/// written.
type WriteItems<'py> = (
    Vec<String>,
    Vec<Result<Value, TagError>>,
    Vec<Bound<'py, PyAny>>,
);

fn write_items<'py>(items: &Bound<'py, PyAny>) -> PyResult<WriteItems<'py>> {
    let mut names = Vec::new();
    let mut values = Vec::new();
    let mut objects = Vec::new();
    for item in items.try_iter()? {
        let item = item?;
        let (tag, value): (String, Bound<'py, PyAny>) = item.extract()?;
        names.push(tag);
        values.push(
            value_from_py(&value)
                .map_err(|e| TagError::new(e.value(items.py()).to_string(), ErrorKind::BadValue)),
        );
        objects.push(value);
    }
    Ok((names, values, objects))
}

/// The pairs to send, and in each place of a value that can't be sent, that tag's failed result.
type Refused = Vec<Option<TagResult>>;

fn pairs(names: &[String], values: Vec<Result<Value, TagError>>) -> (Vec<(&str, Value)>, Refused) {
    let mut sent = Vec::with_capacity(values.len());
    let refused = names
        .iter()
        .zip(values)
        .map(|(name, value)| match value {
            Ok(value) => {
                sent.push((name.as_str(), value));
                None
            }
            Err(error) => Some(TagResult {
                tag: name.clone(),
                value: None,
                data_type: None,
                error: Some(error),
            }),
        })
        .collect();
    (sent, refused)
}

/// The results of the sent pairs with the refused tags' results back in their places.
fn with_refused(refused: Refused, sent: Vec<TagResult>) -> Vec<TagResult> {
    let mut sent = sent.into_iter();
    refused
        .into_iter()
        .filter_map(|r| r.or_else(|| sent.next()))
        .collect()
}

#[pymethods]
impl PySlcDriver {
    #[new]
    #[pyo3(signature = (path, socket_timeout=Some(5.0), connection_size=500, reconnect=true, keep_alive=Some(30.0),
                        max_queue=None, request_deadline=None, hex_dump=false))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        path: &str,
        socket_timeout: Option<f64>,
        connection_size: i64,
        reconnect: bool,
        keep_alive: Option<f64>,
        max_queue: Option<i64>,
        request_deadline: Option<f64>,
        hex_dump: bool,
    ) -> PyResult<Self> {
        Ok(PySlcDriver {
            inner: SlcDriver::with_session(
                path,
                cip_options(socket_timeout, connection_size)?,
                session::with_limits(
                    session::session_options(reconnect, keep_alive)?,
                    max_queue,
                    request_deadline,
                    hex_dump,
                )?,
                tcp_connector(),
            )
            .py()?,
        })
    }

    /// Queues a read; `done(results, error)` is called on the driver's callback thread. Returns its canceller.
    fn read_async(
        &self,
        py: Python<'_>,
        addresses: Vec<String>,
        done: Py<PyAny>,
    ) -> session::PyCanceller {
        session::read_async(py, &self.inner, addresses, done)
    }

    /// Queues a write; `done(results, error)` is called on the driver's callback thread. Returns its canceller.
    fn write_async(
        &self,
        py: Python<'_>,
        items: &Bound<'_, PyAny>,
        done: Py<PyAny>,
    ) -> PyResult<session::PyCanceller> {
        session::write_async(py, &self.inner, items, done)
    }

    #[pyo3(signature = (addresses, interval=1.0, deadband=None))]
    fn subscribe(
        &self,
        py: Python<'_>,
        addresses: Vec<String>,
        interval: f64,
        deadband: Option<f64>,
    ) -> PyResult<PySubscription> {
        session::subscribe(py, &self.inner, addresses, interval, deadband)
    }

    /// Sets (or with None removes) `callback(event, error, attempt, delay)`, called on connection changes.
    fn set_connection_callback(&self, py: Python<'_>, callback: Option<Py<PyAny>>) {
        let callback = callback.map(session::connection_callback);
        py.detach(|| self.inner.set_connection_callback(callback));
    }

    /// 'closed', 'connected' or 'reconnecting'.
    #[getter]
    fn connection_state(&self, py: Python<'_>) -> &'static str {
        session::state_name(py.detach(|| self.inner.connection_state()))
    }

    /// The connection diagnostics as a dict (see `ciplink.subscription._Session.stats`). Never waits for I/O.
    fn stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let stats = py.detach(|| self.inner.stats());
        session::stats_dict(py, &stats)
    }

    /// Zeroes the counters of `stats` and forgets the last error and reconnect cause.
    fn reset_stats(&self, py: Python<'_>) {
        py.detach(|| self.inner.reset_stats());
    }

    fn open(&self, py: Python<'_>) -> PyResult<bool> {
        sync_log_level(py);
        py.detach(|| self.inner.open()).py()
    }

    fn close(&self, py: Python<'_>) -> PyResult<()> {
        sync_log_level(py);
        py.detach(|| self.inner.close()).py()
    }

    #[getter]
    fn connected(&self, py: Python<'_>) -> bool {
        py.detach(|| self.inner.connected())
    }

    #[getter]
    fn target_connected(&self, py: Python<'_>) -> bool {
        py.detach(|| self.inner.target_connected())
    }

    #[getter]
    fn get_connection_size(&self, py: Python<'_>) -> u16 {
        py.detach(|| self.inner.connection_size())
    }

    fn set_connection_size(&self, py: Python<'_>, size: i64) -> PyResult<()> {
        let size = connection_size(size)?;
        py.detach(|| self.inner.set_connection_size(size)).py()
    }

    #[getter]
    fn get_socket_timeout(&self, py: Python<'_>) -> Option<f64> {
        py.detach(|| self.inner.socket_timeout())
            .map(|d| d.as_secs_f64())
    }

    fn set_socket_timeout(&self, py: Python<'_>, seconds: Option<f64>) -> PyResult<()> {
        let t = timeout(seconds)?;
        py.detach(|| self.inner.set_socket_timeout(t)).py()
    }

    #[allow(clippy::too_many_arguments)]
    fn generic_message<'py>(
        &self,
        py: Python<'py>,
        service: &Bound<'py, PyAny>,
        class_code: &Bound<'py, PyAny>,
        instance: &Bound<'py, PyAny>,
        attribute: &Bound<'py, PyAny>,
        request_data: Vec<u8>,
        name: &str,
        connected: bool,
        unconnected_send: bool,
        route_path: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let msg = generic(
            service,
            class_code,
            instance,
            attribute,
            &request_data,
            name,
            connected,
            unconnected_send,
            route_path,
        )?;
        sync_log_level(py);
        let reply = py.detach(|| self.inner.generic_message(&msg)).py()?;
        generic_reply(py, reply)
    }

    fn send_connected(&self, py: Python<'_>, message: Vec<u8>) -> PyResult<Py<PyBytes>> {
        let raw = py.detach(|| self.inner.send_connected_raw(&message));
        bytes_result(py, raw)
    }

    fn send_unconnected(&self, py: Python<'_>, message: Vec<u8>) -> PyResult<Py<PyBytes>> {
        let raw = py.detach(|| self.inner.send_unconnected_raw(&message));
        bytes_result(py, raw)
    }

    fn get_module_info<'py>(&self, py: Python<'py>, slot: i64) -> PyResult<Bound<'py, PyAny>> {
        sync_log_level(py);
        let id = py.detach(|| self.inner.get_module_info(slot)).py()?;
        value_to_py(py, &id.to_value())
    }

    #[pyo3(signature = (route=""))]
    fn get_identity<'py>(&self, py: Python<'py>, route: &str) -> PyResult<Bound<'py, PyAny>> {
        sync_log_level(py);
        let id = py.detach(|| self.inner.identity_at(route)).py()?;
        value_to_py(py, &id.to_value())
    }

    #[pyo3(signature = (route=""))]
    fn get_app<'py>(&self, py: Python<'py>, route: &str) -> PyResult<Option<Bound<'py, PyAny>>> {
        sync_log_level(py);
        let app = py.detach(|| self.inner.app_at(route)).py()?;
        app.map(|app| value_to_py(py, &app.to_value())).transpose()
    }

    #[pyo3(signature = (route=""))]
    fn get_ports(&self, py: Python<'_>, route: &str) -> PyResult<Py<PyList>> {
        sync_log_level(py);
        let ports = py.detach(|| self.inner.ports_at(route)).py()?;
        ports_py(py, ports)
    }

    #[pyo3(signature = (route, port, nodes=None, workers=16))]
    fn browse_port(
        &self,
        py: Python<'_>,
        route: &str,
        port: u16,
        nodes: Option<Vec<String>>,
        workers: usize,
    ) -> PyResult<Py<PyList>> {
        sync_log_level(py);
        let nodes = py
            .detach(|| {
                self.inner
                    .browse_port(route, port, nodes.as_deref(), workers)
            })
            .py()?;
        nodes_py(py, nodes)
    }

    #[pyo3(signature = (route, port, nodes, workers, found))]
    fn scan_port(
        &self,
        py: Python<'_>,
        route: &str,
        port: u16,
        nodes: Option<Vec<String>>,
        workers: usize,
        found: Py<PyAny>,
    ) -> PyResult<()> {
        sync_log_level(py);
        let mut callback = node_callback(found);
        py.detach(|| {
            self.inner
                .scan_port(route, port, nodes.as_deref(), workers, &mut callback.call)
        })
        .py()?;
        callback.finish()
    }

    #[staticmethod]
    fn list_identity<'py>(py: Python<'py>, path: &str) -> PyResult<Bound<'py, PyAny>> {
        sync_log_level(py);
        let id = py.detach(|| SlcDriver::list_identity(path)).py()?;
        identity(py, id)
    }

    #[staticmethod]
    fn discover(py: Python<'_>, broadcast: &str) -> PyResult<Py<PyList>> {
        discover_py(py, broadcast)
    }

    fn read<'py>(&self, py: Python<'py>, addresses: Vec<String>) -> PyResult<Bound<'py, PyList>> {
        session::read(py, &self.inner, addresses)
    }

    fn write<'py>(
        &self,
        py: Python<'py>,
        items: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyList>> {
        session::write(py, &self.inner, items)
    }

    fn get_processor_type(&self, py: Python<'_>) -> PyResult<Option<String>> {
        sync_log_level(py);
        py.detach(|| self.inner.get_processor_type()).py()
    }

    fn get_datalog_queue<'py>(
        &self,
        py: Python<'py>,
        num_data_logs: usize,
        queue_num: u8,
    ) -> PyResult<Bound<'py, PyList>> {
        sync_log_level(py);
        let logs = py
            .detach(|| self.inner.get_datalog_queue(num_data_logs, queue_num))
            .py()?;
        let items = logs
            .iter()
            .map(|v| match v {
                Some(v) => value_to_py(py, v),
                None => Ok(py.None().into_bound(py)),
            })
            .collect::<PyResult<Vec<_>>>()?;
        PyList::new(py, items)
    }

    fn get_file_directory<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        sync_log_level(py);
        let files = py.detach(|| self.inner.get_file_directory()).py()?;
        let dict = PyDict::new(py);
        for (name, file) in files {
            let entry = PyDict::new(py);
            entry.set_item("elements", file.elements)?;
            entry.set_item("length", file.length)?;
            dict.set_item(name, entry)?;
        }
        Ok(dict)
    }
}

// ------------------------------------------------------------------------------------------------ LogixDriver

/// The ControlLogix / CompactLogix / Micro800 driver (`ciplink.LogixDriver`'s core).
#[pyclass(frozen, weakref, module = "ciplink._core", name = "LogixDriver")]
struct PyLogixDriver {
    inner: LogixDriver,
    hook: Arc<SendHook>,
    /// `tags`, `data_types` and what they are built from, kept until the definitions change.
    defs: Mutex<DefsCache>,
}

impl PyLogixDriver {
    /// The built definitions, rebuilt first if the core's changed since they were built.
    fn defs<'a>(slf: &'a Bound<'_, Self>) -> PyResult<MutexGuard<'a, DefsCache>> {
        let py = slf.py();
        let this = slf.get();
        let mut cache = this
            .defs
            .lock_py_attached(py)
            .unwrap_or_else(PoisonError::into_inner);
        if !cache.is_current(this.inner.definitions_version()) {
            let (generation, count) = cache.since();
            let defs = py.detach(|| this.inner.definitions_since(generation, count));
            cache.rebuild(py, &defs, slf.as_any())?;
        }
        Ok(cache)
    }
}

/// A Python callable that replaces the driver's sends (the reference driver's `plc._send = f` for tests and
/// tools): each request frame goes to it instead of the socket, and the frame it passes on to
/// `forward_frame` (the original `_send`) is sent after it returns.
#[derive(Default)]
struct SendHook {
    installed: AtomicBool,
    hook: Mutex<Option<Py<PyAny>>>,
    pending: Mutex<Option<Vec<u8>>>,
}

struct HookTransport {
    inner: Box<dyn Transport>,
    hook: Arc<SendHook>,
}

impl Transport for HookTransport {
    fn send(&mut self, frame: &[u8]) -> ciplink::Result<()> {
        if !self.hook.installed.load(Ordering::Acquire) {
            return self.inner.send(frame);
        }
        let called = Python::attach(|py| {
            let hook = self
                .hook
                .hook
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
                .map(|h| h.clone_ref(py));
            match hook {
                Some(hook) => hook.call1(py, (PyBytes::new(py, frame),)).map(|_| true),
                None => Ok(false),
            }
        });
        let pending = self
            .hook
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        match called {
            Ok(false) => self.inner.send(frame),
            Ok(true) => pending.map_or(Ok(()), |f| self.inner.send(&f)),
            Err(err) => {
                Python::attach(|py| err.print(py));
                Err(Error::comm(
                    ciplink::CommKind::Internal,
                    "failed to send message",
                ))
            }
        }
    }

    fn receive(&mut self) -> ciplink::Result<Vec<u8>> {
        self.inner.receive()
    }

    fn set_timeout(&mut self, timeout: Option<Duration>) -> ciplink::Result<()> {
        self.inner.set_timeout(timeout)
    }
}

fn hook_connector(hook: Arc<SendHook>) -> Connector {
    let tcp = tcp_connector();
    Box::new(move |host, port, timeout| {
        Ok(Box::new(HookTransport {
            inner: tcp(host, port, timeout)?,
            hook: Arc::clone(&hook),
        }) as Box<dyn Transport>)
    })
}

fn text_encoding(name: &str) -> PyResult<TextEncoding> {
    match name {
        "utf-8" | "utf8" => Ok(TextEncoding::Utf8),
        "ascii" => Ok(TextEncoding::Ascii),
        "latin-1" | "latin1" | "iso8859-1" | "iso-8859-1" => Ok(TextEncoding::Latin1),
        "cp1252" | "windows-1252" => Ok(TextEncoding::Cp1252),
        other => Err(PyValueError::new_err(format!(
            "unsupported description encoding {other:?} (utf-8, ascii, latin-1 or cp1252)"
        ))),
    }
}

#[pymethods]
impl PyLogixDriver {
    #[new]
    #[pyo3(signature = (path, init_tags=true, init_program_tags=true, tag_namespace_filter=String::new(),
                        lazy_tags=false, tag_cache_file=None, socket_timeout=Some(5.0), connection_size=4000,
                        reconnect=true, keep_alive=Some(30.0), max_queue=None, request_deadline=None,
                        hex_dump=false))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        path: &str,
        init_tags: bool,
        init_program_tags: bool,
        tag_namespace_filter: String,
        lazy_tags: bool,
        tag_cache_file: Option<std::path::PathBuf>,
        socket_timeout: Option<f64>,
        connection_size: i64,
        reconnect: bool,
        keep_alive: Option<f64>,
        max_queue: Option<i64>,
        request_deadline: Option<f64>,
        hex_dump: bool,
    ) -> PyResult<Self> {
        let options = LogixOptions {
            init_tags,
            init_program_tags,
            tag_namespace_filter,
            lazy_tags,
            tag_cache_file,
            cip: cip_options(socket_timeout, connection_size)?,
        };
        let hook = Arc::new(SendHook::default());
        Ok(PyLogixDriver {
            inner: LogixDriver::with_session(
                path,
                options,
                session::with_limits(
                    session::session_options(reconnect, keep_alive)?,
                    max_queue,
                    request_deadline,
                    hex_dump,
                )?,
                hook_connector(Arc::clone(&hook)),
            )
            .py()?,
            hook,
            defs: Mutex::default(),
        })
    }

    /// Queues a read; `done(results, error)` is called on the driver's callback thread. Returns its canceller.
    fn read_async(
        &self,
        py: Python<'_>,
        tags: Vec<String>,
        done: Py<PyAny>,
    ) -> session::PyCanceller {
        session::read_async(py, &self.inner, tags, done)
    }

    /// Queues a write; `done(results, error)` is called on the driver's callback thread. Returns its canceller.
    fn write_async(
        &self,
        py: Python<'_>,
        items: &Bound<'_, PyAny>,
        done: Py<PyAny>,
    ) -> PyResult<session::PyCanceller> {
        session::write_async(py, &self.inner, items, done)
    }

    #[pyo3(signature = (tags, interval=1.0, deadband=None))]
    fn subscribe(
        &self,
        py: Python<'_>,
        tags: Vec<String>,
        interval: f64,
        deadband: Option<f64>,
    ) -> PyResult<PySubscription> {
        session::subscribe(py, &self.inner, tags, interval, deadband)
    }

    /// Sets (or with None removes) `callback(event, error, attempt, delay)`, called on connection changes.
    fn set_connection_callback(&self, py: Python<'_>, callback: Option<Py<PyAny>>) {
        let callback = callback.map(session::connection_callback);
        py.detach(|| self.inner.set_connection_callback(callback));
    }

    /// 'closed', 'connected' or 'reconnecting'.
    #[getter]
    fn connection_state(&self, py: Python<'_>) -> &'static str {
        session::state_name(py.detach(|| self.inner.connection_state()))
    }

    /// The connection diagnostics as a dict (see `ciplink.subscription._Session.stats`). Never waits for I/O.
    fn stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let stats = py.detach(|| self.inner.stats());
        session::stats_dict(py, &stats)
    }

    /// Zeroes the counters of `stats` and forgets the last error and reconnect cause.
    fn reset_stats(&self, py: Python<'_>) {
        py.detach(|| self.inner.reset_stats());
    }

    /// Installs (or with None removes) the callable that replaces the driver's sends.
    fn set_send_hook(&self, hook: Option<Py<PyAny>>) {
        let installed = hook.is_some();
        *self
            .hook
            .hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = hook;
        self.hook.installed.store(installed, Ordering::Release);
    }

    /// Sends `frame` after the send hook returns (the original `_send` called from inside a hook).
    fn forward_frame(&self, frame: Vec<u8>) {
        *self
            .hook
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(frame);
    }

    fn open(&self, py: Python<'_>) -> PyResult<bool> {
        sync_log_level(py);
        py.detach(|| self.inner.open()).py()
    }

    fn close(&self, py: Python<'_>) -> PyResult<()> {
        sync_log_level(py);
        py.detach(|| self.inner.close()).py()
    }

    #[getter]
    fn connected(&self, py: Python<'_>) -> bool {
        py.detach(|| self.inner.connected())
    }

    #[getter]
    fn get_connection_size(&self, py: Python<'_>) -> u16 {
        py.detach(|| self.inner.connection_size())
    }

    fn set_connection_size(&self, py: Python<'_>, size: i64) -> PyResult<()> {
        let size = connection_size(size)?;
        py.detach(|| self.inner.set_connection_size(size)).py()
    }

    #[getter]
    fn get_socket_timeout(&self, py: Python<'_>) -> Option<f64> {
        py.detach(|| self.inner.socket_timeout())
            .map(|d| d.as_secs_f64())
    }

    fn set_socket_timeout(&self, py: Python<'_>, seconds: Option<f64>) -> PyResult<()> {
        let t = timeout(seconds)?;
        py.detach(|| self.inner.set_socket_timeout(t)).py()
    }

    #[allow(clippy::too_many_arguments)]
    fn generic_message<'py>(
        &self,
        py: Python<'py>,
        service: &Bound<'py, PyAny>,
        class_code: &Bound<'py, PyAny>,
        instance: &Bound<'py, PyAny>,
        attribute: &Bound<'py, PyAny>,
        request_data: Vec<u8>,
        name: &str,
        connected: bool,
        unconnected_send: bool,
        route_path: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let msg = generic(
            service,
            class_code,
            instance,
            attribute,
            &request_data,
            name,
            connected,
            unconnected_send,
            route_path,
        )?;
        sync_log_level(py);
        let reply = py.detach(|| self.inner.generic_message(&msg)).py()?;
        generic_reply(py, reply)
    }

    fn send_connected(&self, py: Python<'_>, message: Vec<u8>) -> PyResult<Py<PyBytes>> {
        let raw = py.detach(|| self.inner.send_connected_raw(&message));
        bytes_result(py, raw)
    }

    fn send_unconnected(&self, py: Python<'_>, message: Vec<u8>) -> PyResult<Py<PyBytes>> {
        let raw = py.detach(|| self.inner.send_unconnected_raw(&message));
        bytes_result(py, raw)
    }

    fn get_module_info<'py>(&self, py: Python<'py>, slot: i64) -> PyResult<Bound<'py, PyAny>> {
        sync_log_level(py);
        let id = py.detach(|| self.inner.get_module_info(slot)).py()?;
        value_to_py(py, &id.to_value())
    }

    #[pyo3(signature = (route=""))]
    fn get_identity<'py>(&self, py: Python<'py>, route: &str) -> PyResult<Bound<'py, PyAny>> {
        sync_log_level(py);
        let id = py.detach(|| self.inner.identity_at(route)).py()?;
        value_to_py(py, &id.to_value())
    }

    #[pyo3(signature = (route=""))]
    fn get_app<'py>(&self, py: Python<'py>, route: &str) -> PyResult<Option<Bound<'py, PyAny>>> {
        sync_log_level(py);
        let app = py.detach(|| self.inner.app_at(route)).py()?;
        app.map(|app| value_to_py(py, &app.to_value())).transpose()
    }

    #[pyo3(signature = (route=""))]
    fn get_ports(&self, py: Python<'_>, route: &str) -> PyResult<Py<PyList>> {
        sync_log_level(py);
        let ports = py.detach(|| self.inner.ports_at(route)).py()?;
        ports_py(py, ports)
    }

    #[pyo3(signature = (route, port, nodes=None, workers=16))]
    fn browse_port(
        &self,
        py: Python<'_>,
        route: &str,
        port: u16,
        nodes: Option<Vec<String>>,
        workers: usize,
    ) -> PyResult<Py<PyList>> {
        sync_log_level(py);
        let nodes = py
            .detach(|| {
                self.inner
                    .browse_port(route, port, nodes.as_deref(), workers)
            })
            .py()?;
        nodes_py(py, nodes)
    }

    #[pyo3(signature = (route, port, nodes, workers, found))]
    fn scan_port(
        &self,
        py: Python<'_>,
        route: &str,
        port: u16,
        nodes: Option<Vec<String>>,
        workers: usize,
        found: Py<PyAny>,
    ) -> PyResult<()> {
        sync_log_level(py);
        let mut callback = node_callback(found);
        py.detach(|| {
            self.inner
                .scan_port(route, port, nodes.as_deref(), workers, &mut callback.call)
        })
        .py()?;
        callback.finish()
    }

    #[staticmethod]
    fn list_identity<'py>(py: Python<'py>, path: &str) -> PyResult<Bound<'py, PyAny>> {
        sync_log_level(py);
        let id = py.detach(|| LogixDriver::list_identity(path)).py()?;
        identity(py, id)
    }

    #[staticmethod]
    fn discover(py: Python<'_>, broadcast: &str) -> PyResult<Py<PyList>> {
        discover_py(py, broadcast)
    }

    fn get_plc_info<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        sync_log_level(py);
        let info = py.detach(|| self.inner.get_plc_info()).py()?;
        let dict = value_to_py(py, &info.identity.to_value())?;
        dict.set_item("keyswitch", info.keyswitch)?;
        Ok(dict)
    }

    fn get_plc_name(&self, py: Python<'_>) -> PyResult<String> {
        sync_log_level(py);
        py.detach(|| self.inner.get_plc_name()).py()
    }

    #[getter]
    fn name(&self, py: Python<'_>) -> Option<String> {
        py.detach(|| self.inner.name())
    }

    #[getter]
    fn revision_major(&self, py: Python<'_>) -> u32 {
        py.detach(|| self.inner.revision_major())
    }

    #[getter]
    fn micro800(&self, py: Python<'_>) -> bool {
        py.detach(|| self.inner.micro800())
    }

    #[getter]
    fn get_use_instance_ids(&self, py: Python<'_>) -> bool {
        py.detach(|| self.inner.use_instance_ids())
    }

    fn set_use_instance_ids(&self, py: Python<'_>, on: bool) {
        py.detach(|| self.inner.set_use_instance_ids(on))
    }

    #[getter]
    fn tag_table_version(&self, py: Python<'_>) -> Option<(i16, i16, i32, i32, i32)> {
        py.detach(|| self.inner.tag_table_version())
    }

    /// The PLC clock as a Tag whose value is the microseconds since 1970 UTC.
    fn get_plc_time<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        sync_log_level(py);
        let mut result = py.detach(|| self.inner.get_plc_time()).py()?;
        if let Some(Value::Struct(map)) = &result.value {
            result.value = map.get("microseconds").cloned();
        }
        tag_result(py, &result)
    }

    #[pyo3(signature = (microseconds=None))]
    fn set_plc_time<'py>(
        &self,
        py: Python<'py>,
        microseconds: Option<u64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        sync_log_level(py);
        let result = py.detach(|| self.inner.set_plc_time(microseconds)).py()?;
        tag_result(py, &result)
    }

    /// The tag dicts of a tag list upload: with `cache` those of `tags`, else new ones sharing the data type
    /// dicts of `data_types`.
    #[pyo3(signature = (program=None, cache=true, tag_namespace_filter=""))]
    fn get_tag_list<'py>(
        slf: &Bound<'py, Self>,
        program: Option<String>,
        cache: bool,
        tag_namespace_filter: &str,
    ) -> PyResult<Bound<'py, PyList>> {
        let py = slf.py();
        sync_log_level(py);
        let this = slf.get();
        let tags = py
            .detach(|| {
                this.inner
                    .get_tag_list(program.as_deref(), cache, tag_namespace_filter)
            })
            .py()?;
        let mut defs = Self::defs(slf)?;
        if cache && let Some(cached) = defs.tags(py) {
            let found = tags
                .iter()
                .map(|t| cached.get_item(&t.tag_name))
                .collect::<PyResult<Option<Vec<_>>>>()?;
            if let Some(found) = found {
                return PyList::new(py, found);
            }
        }
        defs.tag_dicts(py, &tags, &[])
    }

    fn check_tag_table(&self, py: Python<'_>) -> PyResult<bool> {
        sync_log_level(py);
        py.detach(|| self.inner.check_tag_table()).py()
    }

    /// Resolves (and lazily loads) a tag or member; the wrapper reads the result from `tags`. Raises the core's
    /// error.
    fn get_tag_info(&self, py: Python<'_>, tag_name: &str) -> PyResult<()> {
        sync_log_level(py);
        py.detach(|| self.inner.get_tag_info(tag_name).map(drop))
            .py()
    }

    /// The reference driver's `tags`: {name: tag dict}, type classes included, kept until the definitions
    /// change.
    #[getter]
    fn tags<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyDict>> {
        let defs = Self::defs(slf)?;
        Ok(defs.tags(slf.py()).unwrap_or_else(|| PyDict::new(slf.py())))
    }

    /// The reference driver's `data_types`: {name: data type dict}, the dicts of `tags`.
    #[getter]
    fn data_types<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyDict>> {
        let defs = Self::defs(slf)?;
        Ok(defs
            .data_types(slf.py())
            .unwrap_or_else(|| PyDict::new(slf.py())))
    }

    /// The reference driver's `tags_json`: a new copy of `tags` without type classes.
    fn tags_json<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyDict>> {
        let tags = Self::tags(slf)?;
        defs::tags_json(slf.py(), &tags)
    }

    /// The dict of a tag or member in `tags`, None if it is not there (`get_tag_info` then asks the core,
    /// which loads a lazy tag or raises the reference driver's error).
    fn cached_tag_info<'py>(
        slf: &Bound<'py, Self>,
        tag_name: &str,
    ) -> PyResult<Option<Bound<'py, PyDict>>> {
        let Ok((_, base, attrs)) = ciplink::logix::types::split_tag_name(tag_name) else {
            return Ok(None);
        };
        let mut defs = Self::defs(slf)?;
        defs.tag_info(slf.py(), &base, &attrs)
    }

    /// Changes whenever the tag definitions change.
    #[getter]
    fn definitions_version(&self) -> u64 {
        self.inner.definitions_version()
    }

    /// The reference driver's `info` (a new dict).
    fn info<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let info = py.detach(|| self.inner.info());
        controller_info(py, &info)
    }

    /// Shares the tag definitions of another connection to the same controller.
    fn share_tags_from(&self, py: Python<'_>, other: &Bound<'_, PyLogixDriver>) {
        let other = other.get();
        py.detach(|| self.inner.share_tags_from(&other.inner))
    }

    /// Drops the tag definitions.
    fn clear_tags(&self, py: Python<'_>) {
        py.detach(|| self.inner.set_tags(IndexMap::new()))
    }

    fn read<'py>(&self, py: Python<'py>, tags: Vec<String>) -> PyResult<Bound<'py, PyList>> {
        session::read(py, &self.inner, tags)
    }

    fn write<'py>(
        &self,
        py: Python<'py>,
        items: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyList>> {
        session::write(py, &self.inner, items)
    }

    fn read_planned<'py>(
        &self,
        py: Python<'py>,
        tags: Vec<String>,
        together: Vec<String>,
    ) -> PyResult<Bound<'py, PyList>> {
        sync_log_level(py);
        let results = py
            .detach(|| {
                let tags: Vec<&str> = tags.iter().map(String::as_str).collect();
                let together: Vec<&str> = together.iter().map(String::as_str).collect();
                self.inner.read_planned(&tags, &together)
            })
            .py()?;
        tag_results(py, &results)
    }

    #[pyo3(signature = (tag_names, language=DEFAULT_LANGUAGE, encoding="utf-8"))]
    fn get_tag_descriptions<'py>(
        &self,
        py: Python<'py>,
        tag_names: Vec<String>,
        language: u16,
        encoding: &str,
    ) -> PyResult<Bound<'py, PyList>> {
        let encoding = text_encoding(encoding)?;
        sync_log_level(py);
        let results = py
            .detach(|| {
                let refs: Vec<&str> = tag_names.iter().map(String::as_str).collect();
                self.inner.get_tag_descriptions(&refs, language, encoding)
            })
            .py()?;
        tag_results(py, &results)
    }

    /// Metadata authentication with (certificate, DER private key), or the bundled credentials if None.
    #[pyo3(signature = (certificate=None, private_key_der=None))]
    fn authenticate_metadata<'py>(
        &self,
        py: Python<'py>,
        certificate: Option<Vec<u8>>,
        private_key_der: Option<Vec<u8>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let credentials = match (certificate, private_key_der) {
            (Some(cert), Some(key)) => Some(LogixMetadataCredentials::new(&cert, &key).py()?),
            _ => None,
        };
        sync_log_level(py);
        let result = py.detach(|| self.inner.authenticate_metadata(credentials.as_ref()));
        tag_result(py, &result)
    }

    /// Starts a controller-side trend of `tags` on a connection of its own.
    #[pyo3(signature = (tags, period_us, capacity, duration=None))]
    fn trend(
        &self,
        py: Python<'_>,
        tags: Vec<String>,
        period_us: u64,
        capacity: usize,
        duration: Option<f64>,
    ) -> PyResult<PyTrend> {
        let duration = match duration {
            None => None,
            Some(s) if s.is_finite() && s > 0.0 => Some(Duration::from_secs_f64(s)),
            Some(_) => {
                return Err(PyValueError::new_err(
                    "duration must be a positive finite number of seconds or None",
                ));
            }
        };
        let options = TrendOptions {
            period: Duration::from_micros(period_us),
            capacity,
            duration,
        };
        sync_log_level(py);
        let trend = py
            .detach(|| {
                let refs: Vec<&str> = tags.iter().map(String::as_str).collect();
                self.inner.trend(&refs, options)
            })
            .py()?;
        Ok(PyTrend { inner: trend })
    }

    /// Moves the reload backoff clock forward (tests).
    fn advance_clock(&self, py: Python<'_>, seconds: f64) {
        let by = Duration::from_secs_f64(seconds.max(0.0));
        py.detach(|| self.inner.advance_clock(by))
    }

    fn __str__(&self, py: Python<'_>) -> String {
        py.detach(|| self.inner.to_string())
    }
}

// ------------------------------------------------------------------------------------------------ trend

/// A running controller-side trend (`ciplink.trend.Trend`'s core).
#[pyclass(frozen, module = "ciplink._core", name = "Trend")]
struct PyTrend {
    inner: Trend,
}

#[pymethods]
impl PyTrend {
    /// (tag, data type) of each pen.
    #[getter]
    fn pens(&self) -> Vec<(String, &'static str)> {
        self.inner
            .pens()
            .iter()
            .map(|p| (p.tag.clone(), p.data_type))
            .collect()
    }

    #[getter]
    fn period_us(&self) -> u128 {
        self.inner.period().as_micros()
    }

    #[getter]
    fn start_time_us(&self) -> u64 {
        self.inner.start_time_us()
    }

    #[getter]
    fn running(&self) -> bool {
        self.inner.running()
    }

    #[getter]
    fn received(&self) -> u64 {
        self.inner.received()
    }

    #[getter]
    fn dropped(&self) -> u64 {
        self.inner.dropped()
    }

    /// The trend's error as a ciplink exception, None if it has not failed.
    #[getter]
    fn error(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        match self.inner.error() {
            Some(err) => Ok(Some(
                make_py_err(py, &err)?.value(py).clone().into_any().unbind(),
            )),
            None => Ok(None),
        }
    }

    /// The samples since the last read as (timestamp_us, elapsed_us, values) tuples.
    fn read<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let samples = self.inner.read().py()?;
        let items = samples
            .iter()
            .map(|s| {
                let values = s
                    .values
                    .iter()
                    .map(|v| value_to_py(py, v))
                    .collect::<PyResult<Vec<_>>>()?;
                (s.timestamp_us, s.elapsed_us, PyTuple::new(py, values)?).into_pyobject(py)
            })
            .collect::<PyResult<Vec<_>>>()?;
        PyList::new(py, items)
    }

    fn close(&self, py: Python<'_>) -> PyResult<()> {
        py.detach(|| self.inner.close()).py()
    }
}

// ------------------------------------------------------------------------------------------------ status

/// The lookup tables of `ciplink.cip.status_info`: name -> list of (key, text) sorted by key.
#[pyfunction]
fn status_tables(py: Python<'_>) -> PyResult<Bound<'_, PyDict>> {
    use ciplink::status as s;
    let tables = PyDict::new(py);
    tables.set_item("service_status", s::SERVICE_STATUS)?;
    tables.set_item("extend_codes", s::EXTEND_CODES)?;
    tables.set_item("encap_status", s::ENCAP_STATUS)?;
    tables.set_item("keyswitch", s::KEYSWITCH)?;
    tables.set_item("external_access", s::EXTERNAL_ACCESS)?;
    tables.set_item("states", s::STATES)?;
    tables.set_item("product_types", s::PRODUCT_TYPES)?;
    tables.set_item("vendors", s::VENDORS)?;
    tables.set_item("pccc_error", s::PCCC_ERROR_CODE)?;
    Ok(tables)
}

/// Text of a CIP general status.
#[pyfunction]
fn service_status_text(status: u8) -> String {
    ciplink::status::service_status_text(status)
}

/// Text of the extended status after the general status at `msg[start]`, None if there is none.
#[pyfunction]
fn extended_status_text(msg: &[u8], start: usize) -> Option<String> {
    ciplink::status::extended_status_text(msg, start)
}

/// The first extended status word after the general status at `msg[start]`, None if there is none.
#[pyfunction]
fn extended_status_code(msg: &[u8], start: usize) -> Option<u16> {
    ciplink::status::extended_status_code(msg, start)
}

/// The `ErrorKind` value of a CIP general status and its first extended status word.
#[pyfunction]
#[pyo3(signature = (status, ext=None))]
fn status_kind(status: u8, ext: Option<u16>) -> &'static str {
    ciplink::status::status_kind(status, ext).as_str()
}

/// The metadata credentials sealed into the library: (certificate, DER private key).
#[pyfunction]
fn load_metadata_bundle(py: Python<'_>) -> PyResult<(Bound<'_, PyBytes>, Bound<'_, PyBytes>)> {
    let (certificate, private_key) = ciplink::logix::bundle::load_bundled().py()?;
    Ok((
        PyBytes::new(py, &certificate),
        PyBytes::new(py, &private_key),
    ))
}

// ------------------------------------------------------------------------------------------------ module

static LOGGER: PyLogger = PyLogger;

#[pymodule]
fn _core(m: &Bound<'_, PyModule>) -> PyResult<()> {
    // another extension in the process may have installed a logger already: then the records go there
    if log::set_logger(&LOGGER).is_ok() {
        sync_log_level(m.py());
    }
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    m.add_class::<PyCipDriver>()?;
    m.add_class::<PySlcDriver>()?;
    m.add_class::<PyLogixDriver>()?;
    m.add_class::<s7plus::PyS7PlusDriver>()?;
    m.add_class::<s7::PyS7Driver>()?;
    m.add_class::<opcua::PyOpcUaDriver>()?;
    m.add_class::<PyTrend>()?;
    m.add_class::<PySubscription>()?;
    m.add_class::<session::PyCanceller>()?;
    m.add_class::<server::PyTagServer>()?;
    m.add_class::<adapter::PyAdapter>()?;
    m.add_class::<modbus::PyModbusDriver>()?;
    m.add_function(wrap_pyfunction!(server::server_main, m)?)?;
    m.add_function(wrap_pyfunction!(status_tables, m)?)?;
    m.add_function(wrap_pyfunction!(service_status_text, m)?)?;
    m.add_function(wrap_pyfunction!(extended_status_text, m)?)?;
    m.add_function(wrap_pyfunction!(extended_status_code, m)?)?;
    m.add_function(wrap_pyfunction!(status_kind, m)?)?;
    m.add_function(wrap_pyfunction!(load_metadata_bundle, m)?)?;
    Ok(())
}
