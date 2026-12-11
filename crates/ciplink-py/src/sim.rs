//! The simulated Logix controller for Python (`ciplink.sim`): ciplink-sim served from a Python host that answers
//! the requests against a byte image of controller memory it owns.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ciplink_sim::{ConfigError, Fault, Server, Simulator, UdpServer};
use pyo3::exceptions::{PyRuntimeError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::sync::MutexExt;
use pyo3::types::{PyBytes, PyDict, PyMemoryView, PySlice};

/// The longest wait_pending waits in the core before it looks for stop() and signals.
const SLICE: Duration = Duration::from_millis(100);

fn value_error(e: ConfigError) -> PyErr {
    PyValueError::new_err(e.0)
}

fn json_error(e: serde_json::Error) -> PyErr {
    PyValueError::new_err(format!("invalid JSON: {e}"))
}

/// A simulated Logix controller; see `ciplink.sim.LogixSim`.
#[pyclass(name = "LogixSim", module = "ciplink._core")]
pub struct PyLogixSim {
    sim: Simulator,
    /// The memory lent to the simulator while it services requests, reused across calls.
    scratch: Mutex<Vec<u8>>,
    servers: Mutex<Option<(Server, Option<UdpServer>)>>,
    stopped: AtomicBool,
}

impl PyLogixSim {
    fn memory_len(&self) -> usize {
        self.sim.with_logix(|l| l.memory_len()).unwrap_or(0)
    }
}

/// A writable byte view of `image`, which must be C-contiguous and `len` bytes long.
fn byte_view<'py>(image: &Bound<'py, PyAny>, len: usize) -> PyResult<Bound<'py, PyAny>> {
    let view = PyMemoryView::from(image)?.call_method1("cast", ("B",))?;
    if view.getattr("readonly")?.extract::<bool>()? {
        return Err(PyTypeError::new_err("the image must be a writable buffer"));
    }
    let n: usize = view.getattr("nbytes")?.extract()?;
    if n != len {
        return Err(PyValueError::new_err(format!(
            "the image is {n} bytes, the controller memory {len}"
        )));
    }
    Ok(view)
}

#[pymethods]
impl PyLogixSim {
    /// A simulator of the Logix controller of a config: JSON text, or a JSON file when `path` is given.
    #[new]
    #[pyo3(signature = (config = None, path = None, deferred = true))]
    fn new(
        py: Python<'_>,
        config: Option<&str>,
        path: Option<PathBuf>,
        deferred: bool,
    ) -> PyResult<Self> {
        crate::sync_log_level(py);
        let sim = match (config, path) {
            (Some(text), None) => Simulator::from_json(text),
            (None, Some(path)) => Simulator::from_file(path),
            _ => return Err(PyValueError::new_err("give either a config or a path")),
        }
        .map_err(value_error)?;
        let Some(len) = sim.with_logix(|l| l.memory_len()) else {
            return Err(PyValueError::new_err(
                "only a Logix controller is simulated here",
            ));
        };
        sim.set_deferred(deferred);
        Ok(PyLogixSim {
            sim,
            scratch: Mutex::new(vec![0; len]),
            servers: Mutex::new(None),
            stopped: AtomicBool::new(false),
        })
    }

    /// Serves EtherNet/IP over TCP on host:port (port 0: a free one) and, with `udp`, answers ListIdentity over
    /// UDP on the same address and port; returns the bound (host, port).
    #[pyo3(signature = (host = "127.0.0.1".to_string(), port = 44818, udp = false))]
    fn serve(&self, py: Python<'_>, host: String, port: u16, udp: bool) -> PyResult<(String, u16)> {
        if self.stopped.load(Ordering::SeqCst) {
            return Err(PyRuntimeError::new_err("the simulator is stopped"));
        }
        let mut servers = self
            .servers
            .lock_py_attached(py)
            .map_err(|_| PyRuntimeError::new_err("the simulator is unusable"))?;
        if servers.is_some() {
            return Err(PyRuntimeError::new_err("the simulator is serving already"));
        }
        let host = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host
        };
        let sim = self.sim.clone();
        let started = py.detach(move || -> std::io::Result<_> {
            let server = sim.serve(&format!("{host}:{port}"))?;
            let bound = server.addr();
            let udp = if udp {
                Some(sim.serve_udp(&bound.to_string())?)
            } else {
                None
            };
            Ok((server, udp))
        })?;
        let addr = started.0.addr();
        *servers = Some(started);
        Ok((addr.ip().to_string(), addr.port()))
    }

    /// (host, port) the simulator serves on, None before `serve` and after `stop`.
    #[getter]
    fn address(&self, py: Python<'_>) -> Option<(String, u16)> {
        let servers = self.servers.lock_py_attached(py).ok()?;
        let addr = servers.as_ref()?.0.addr();
        Some((addr.ip().to_string(), addr.port()))
    }

    /// Stops for good: requests waiting are dropped unanswered (their connections close), later ones too, and the
    /// servers stop.
    fn stop(&self, py: Python<'_>) {
        self.stopped.store(true, Ordering::SeqCst);
        self.sim.shutdown();
        let taken = self
            .servers
            .lock_py_attached(py)
            .map_or(None, |mut s| s.take());
        py.detach(move || drop(taken));
    }

    /// Bytes of controller memory: the length of the image `service` takes.
    #[getter(memory_len)]
    fn get_memory_len(&self) -> usize {
        self.memory_len()
    }

    /// (offset, len, bit) of a tag's bytes in controller memory, None if there is no such tag.
    #[pyo3(signature = (name, program = None))]
    fn tag_region(&self, name: &str, program: Option<&str>) -> Option<(usize, usize, Option<u8>)> {
        self.sim
            .with_logix(|l| l.tag_region(program, name))
            .flatten()
    }

    /// The layout of a structure type as a dict, None if there is none.
    fn type_layout<'py>(
        &self,
        py: Python<'py>,
        name: &str,
    ) -> PyResult<Option<Bound<'py, PyDict>>> {
        let Some(layout) = self.sim.with_logix(|l| l.type_layout(name)).flatten() else {
            return Ok(None);
        };
        let d = PyDict::new(py);
        d.set_item("name", &layout.name)?;
        d.set_item("template_id", layout.template_id)?;
        d.set_item("size", layout.size)?;
        let members = layout
            .members
            .iter()
            .map(|m| {
                let md = PyDict::new(py);
                md.set_item("name", &m.name)?;
                md.set_item("offset", m.offset)?;
                md.set_item("bit", m.bit)?;
                md.set_item("data_type", &m.data_type)?;
                md.set_item("dim", m.dim)?;
                md.set_item("hidden", m.hidden)?;
                Ok(md)
            })
            .collect::<PyResult<Vec<_>>>()?;
        d.set_item("members", members)?;
        Ok(Some(d))
    }

    /// Requests wait for `service`; switching it off answers those waiting from the simulator's own memory.
    #[getter]
    fn get_deferred(&self) -> bool {
        self.sim.is_deferred()
    }

    #[setter]
    fn set_deferred(&self, py: Python<'_>, on: bool) {
        let sim = self.sim.clone();
        py.detach(move || sim.set_deferred(on));
    }

    /// Some request waits for `service`.
    fn pending(&self) -> bool {
        self.sim.pending()
    }

    /// Waits up to `timeout` seconds (None: no limit) until some request waits for `service`; says whether one
    /// does. False at once when not deferred or stopped.
    #[pyo3(signature = (timeout = None))]
    fn wait_pending(&self, py: Python<'_>, timeout: Option<f64>) -> PyResult<bool> {
        let timeout = timeout
            .map(|t| {
                Duration::try_from_secs_f64(t)
                    .map_err(|_| PyValueError::new_err("timeout must be a number of seconds >= 0"))
            })
            .transpose()?;
        let deadline = timeout.map(|t| Instant::now() + t);
        loop {
            // short waits, so Ctrl+C gets through
            let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
            let slice = left.map_or(SLICE, |l| l.min(SLICE));
            let sim = self.sim.clone();
            if py.detach(move || sim.wait_pending(Some(slice))) {
                return Ok(true);
            }
            py.check_signals()?;
            let over = left.is_some_and(|l| l <= slice);
            if over || self.stopped.load(Ordering::SeqCst) || !self.sim.is_deferred() {
                return Ok(false);
            }
        }
    }

    /// Answers up to `max_frames` waiting requests (None: all) against `image`, a writable C-contiguous buffer of
    /// `memory_len` bytes, and copies back the ranges they wrote; None answers them from the simulator's own
    /// memory. Returns {"requests", "writes": [(offset, len)], "clock_set_us"}.
    #[pyo3(signature = (image = None, max_frames = None))]
    fn service<'py>(
        &self,
        py: Python<'py>,
        image: Option<Bound<'py, PyAny>>,
        max_frames: Option<usize>,
    ) -> PyResult<Bound<'py, PyDict>> {
        let mut scratch = self
            .scratch
            .lock_py_attached(py)
            .map_err(|_| PyRuntimeError::new_err("the simulator is unusable"))?;
        let mem: &mut Vec<u8> = &mut scratch;
        let view = match &image {
            Some(image) => {
                let view = byte_view(image, mem.len())?;
                let bytes = view.call_method0("tobytes")?;
                mem.copy_from_slice(bytes.cast::<PyBytes>()?.as_bytes());
                Some(view)
            }
            None => None,
        };
        let own = view.is_none();
        let sim = self.sim.clone();
        let max = max_frames.unwrap_or(usize::MAX);
        let serviced = py.detach(move || {
            // the simulator's own memory is lent back to it for the call
            if own {
                sim.with_logix(|l| l.swap_memory(mem)).transpose()?;
            }
            let serviced = sim.service(mem, max);
            if own {
                sim.with_logix(|l| l.swap_memory(mem)).transpose()?;
            }
            serviced
        });
        let serviced = serviced.map_err(value_error)?;
        if let Some(view) = &view {
            for &(offset, len) in &serviced.writes {
                let (o, n) = (offset as usize, len as usize);
                let range = PySlice::new(py, o as isize, (o + n) as isize, 1);
                view.set_item(range, PyBytes::new(py, &scratch[o..o + n]))?;
            }
        }
        let d = PyDict::new(py);
        d.set_item("requests", serviced.requests)?;
        d.set_item("writes", serviced.writes)?;
        d.set_item("clock_set_us", serviced.clock_set_us)?;
        Ok(d)
    }

    /// Sets the identity status word and the ListIdentity state byte, e.g. (0x3060, 3) for Remote Run.
    fn set_identity_status(&self, status: u16, state: u8) {
        self.sim.set_identity_status(status, state);
    }

    /// Fixes the controller clock at `us` microseconds since 1970 UTC; None goes back to the host clock.
    #[pyo3(signature = (us))]
    fn set_clock_us(&self, us: Option<u64>) {
        self.sim.with_logix(|l| l.set_clock_us(us));
    }

    /// The controller clock, microseconds since 1970 UTC.
    #[getter]
    fn clock_us(&self) -> u64 {
        self.sim.with_logix(|l| l.clock_us()).unwrap_or(0)
    }

    /// The value of a tag path in the simulator's own memory, as JSON text.
    fn value(&self, path: &str) -> PyResult<String> {
        let value = self.sim.value(path).map_err(value_error)?;
        serde_json::to_string(&value).map_err(json_error)
    }

    /// Sets the value of a tag path in the simulator's own memory from JSON text.
    fn set_value(&self, path: &str, value: &str) -> PyResult<()> {
        let value = serde_json::from_str(value).map_err(json_error)?;
        self.sim.set_value(path, &value).map_err(value_error)
    }

    /// Injects a fault given as JSON text (as the simulator binary's fault command).
    fn inject(&self, fault: &str) -> PyResult<()> {
        let spec = serde_json::from_str(fault).map_err(json_error)?;
        self.sim
            .inject(Fault::from_json(&spec).map_err(value_error)?);
        Ok(())
    }

    /// Removes every fault.
    fn clear_faults(&self) {
        self.sim.clear_faults();
    }

    /// The number of requests (encapsulation frames) received so far.
    #[getter]
    fn requests(&self) -> u64 {
        self.sim.requests()
    }

    /// Starts or stops keeping every request frame received.
    fn record(&self, on: bool) {
        self.sim.record(on);
    }

    /// The request frames received since recording started or the last call.
    fn take_received<'py>(&self, py: Python<'py>) -> Vec<Bound<'py, PyBytes>> {
        self.sim
            .take_received()
            .iter()
            .map(|f| PyBytes::new(py, f))
            .collect()
    }
}
