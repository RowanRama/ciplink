//! The classic S7 driver for Python (`ciplink.S7Driver`'s core): S7-300 / S7-400, and S7-1200 / S7-1500 with
//! PUT/GET, over S7comm.

use std::time::Duration;

use ciplink::s7::{CpuInfo, S7Driver, S7Options};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyString};

use crate::session::{self, PySubscription};
use crate::{IntoPy, pairs, sync_log_level, tag_results, write_items, written_results};

fn seconds(s: f64) -> PyResult<Duration> {
    if s.is_finite() && s > 0.0 {
        Ok(Duration::from_secs_f64(s))
    } else {
        Err(PyValueError::new_err(
            "socket_timeout must be a positive finite number of seconds",
        ))
    }
}

fn info_dict<'py>(py: Python<'py>, i: &CpuInfo) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("order_number", &i.order_number)?;
    d.set_item("firmware", &i.firmware)?;
    d.set_item("module_type", &i.module_type)?;
    d.set_item("module_name", &i.module_name)?;
    d.set_item("station_name", &i.station_name)?;
    d.set_item("serial_number", &i.serial_number)?;
    d.set_item("pdu_size", i.pdu_size)?;
    Ok(d)
}

/// The classic S7 driver (`ciplink.S7Driver`'s core).
#[pyclass(frozen, module = "ciplink._core", name = "S7Driver")]
pub(crate) struct PyS7Driver {
    inner: S7Driver,
}

// as for the other drivers: stopping the session joins threads that may be waiting for the GIL
impl Drop for PyS7Driver {
    fn drop(&mut self) {
        Python::attach(|py| py.detach(|| self.inner.stop()));
    }
}

#[pymethods]
impl PyS7Driver {
    #[new]
    #[pyo3(signature = (path, rack=0, slot=1, connection_type=1, local_tsap=0x0100, remote_tsap=None,
                        pdu_size=960, max_items=20, socket_timeout=5.0, reconnect=true, keep_alive=Some(30.0),
                        max_queue=None, request_deadline=None, hex_dump=false))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        path: &str,
        rack: u8,
        slot: u8,
        connection_type: u8,
        local_tsap: u16,
        remote_tsap: Option<u16>,
        pdu_size: u16,
        max_items: u16,
        socket_timeout: f64,
        reconnect: bool,
        keep_alive: Option<f64>,
        max_queue: Option<usize>,
        request_deadline: Option<f64>,
        hex_dump: bool,
    ) -> PyResult<Self> {
        let options = S7Options {
            socket_timeout: seconds(socket_timeout)?,
            rack,
            slot,
            connection_type,
            local_tsap,
            remote_tsap,
            pdu_size,
            max_items,
        };
        let session = session::with_limits(
            session::session_options(reconnect, keep_alive)?,
            max_queue,
            request_deadline,
            hex_dump,
        )?;
        Ok(PyS7Driver {
            inner: S7Driver::with_session(path, options, session).py()?,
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
    fn connected(&self) -> bool {
        self.inner.connected()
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

    /// Sets (or with None removes) `callback(event, error, attempt, delay)`, called on connection changes.
    fn set_connection_callback(&self, py: Python<'_>, callback: Option<Py<PyAny>>) {
        let callback = callback.map(session::connection_callback);
        py.detach(|| self.inner.set_connection_callback(callback));
    }

    fn read<'py>(&self, py: Python<'py>, tags: Vec<String>) -> PyResult<Bound<'py, PyList>> {
        sync_log_level(py);
        let results = py
            .detach(|| {
                let refs: Vec<&str> = tags.iter().map(String::as_str).collect();
                self.inner.read(&refs)
            })
            .py()?;
        tag_results(py, &results)
    }

    fn write<'py>(
        &self,
        py: Python<'py>,
        items: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyList>> {
        let (names, values, objects) = write_items(items)?;
        sync_log_level(py);
        let results = py
            .detach(|| self.inner.write(&pairs(&names, values)))
            .py()?;
        written_results(py, &results, &objects)
    }

    /// Queues a read; `done(results, error)` is called on the driver's callback thread.
    fn read_async(&self, py: Python<'_>, tags: Vec<String>, done: Py<PyAny>) {
        sync_log_level(py);
        let callback = session::completion(done, None);
        py.detach(|| {
            let refs: Vec<&str> = tags.iter().map(String::as_str).collect();
            self.inner.read_async(&refs).on_complete(callback);
        });
    }

    /// Queues a write; `done(results, error)` is called on the driver's callback thread.
    fn write_async(
        &self,
        py: Python<'_>,
        items: &Bound<'_, PyAny>,
        done: Py<PyAny>,
    ) -> PyResult<()> {
        let (names, values, objects) = write_items(items)?;
        let callback =
            session::completion(done, Some(objects.into_iter().map(Bound::unbind).collect()));
        sync_log_level(py);
        py.detach(|| {
            self.inner
                .write_async(&pairs(&names, values))
                .on_complete(callback)
        });
        Ok(())
    }

    #[pyo3(signature = (tags, interval=1.0, deadband=None))]
    fn subscribe(
        &self,
        py: Python<'_>,
        tags: Vec<String>,
        interval: f64,
        deadband: Option<f64>,
    ) -> PyResult<PySubscription> {
        let options = session::subscribe_options(interval, deadband)?;
        let sub = py
            .detach(|| {
                let refs: Vec<&str> = tags.iter().map(String::as_str).collect();
                self.inner.subscribe(&refs, options)
            })
            .py()?;
        Ok(PySubscription::new(sub))
    }

    /// The CPU identity (Read SZL) as a dict.
    fn get_plc_info<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        sync_log_level(py);
        let info = py.detach(|| self.inner.cpu_info()).py()?;
        info_dict(py, &info)
    }

    /// The negotiated PDU size, None before the first open.
    #[getter]
    fn pdu_size(&self, py: Python<'_>) -> Option<u16> {
        py.detach(|| self.inner.pdu_size())
    }

    fn get_socket_timeout(&self, py: Python<'_>) -> f64 {
        py.detach(|| self.inner.socket_timeout()).as_secs_f64()
    }

    fn set_socket_timeout(&self, py: Python<'_>, seconds_: f64) -> PyResult<()> {
        let timeout = seconds(seconds_)?;
        py.detach(|| self.inner.set_socket_timeout(timeout)).py()
    }

    fn __str__<'py>(&self, py: Python<'py>) -> Bound<'py, PyString> {
        PyString::new(py, &self.inner.to_string())
    }
}
