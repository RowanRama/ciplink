//! The classic S7 driver for Python (`ciplink.S7Driver`'s core): S7-300 / S7-400, and S7-1200 / S7-1500 with
//! PUT/GET, over S7comm.

use ciplink::prelude::*;
use ciplink::s7::{CpuInfo, S7Driver, S7Options};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyString};

use crate::modbus::seconds;
use crate::session::{self, PySubscription};
use crate::{IntoPy, sync_log_level};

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

/// `value` if it is `min` to `max`, as the option's type; else a ValueError naming the argument and its range
/// (rather than the OverflowError of a plain conversion).
fn in_range<T: TryFrom<i64>>(value: i64, name: &str, min: i64, max: i64) -> PyResult<T> {
    (min..=max)
        .contains(&value)
        .then(|| T::try_from(value).ok())
        .flatten()
        .ok_or_else(|| PyValueError::new_err(format!("{name} must be {min} to {max}")))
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
                        pdu_size=960, max_items=20, socket_timeout=Some(5.0), reconnect=true, keep_alive=Some(30.0),
                        max_queue=None, request_deadline=None, hex_dump=false))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        path: &str,
        rack: i64,
        slot: i64,
        connection_type: i64,
        local_tsap: i64,
        remote_tsap: Option<i64>,
        pdu_size: i64,
        max_items: i64,
        socket_timeout: Option<f64>,
        reconnect: bool,
        keep_alive: Option<f64>,
        max_queue: Option<i64>,
        request_deadline: Option<f64>,
        hex_dump: bool,
    ) -> PyResult<Self> {
        let options = S7Options {
            socket_timeout: seconds(socket_timeout, "socket_timeout")?,
            rack: in_range(rack, "rack", 0, 7)?,
            slot: in_range(slot, "slot", 0, 31)?,
            connection_type: in_range(connection_type, "connection_type", 0, 255)?,
            local_tsap: in_range(local_tsap, "local_tsap", 0, 0xFFFF)?,
            remote_tsap: remote_tsap
                .map(|t| in_range(t, "remote_tsap", 0, 0xFFFF))
                .transpose()?,
            // the CPU never negotiates less than 64 bytes, and the driver refuses a smaller answer
            pdu_size: in_range(pdu_size, "pdu_size", 64, 0xFFFF)?,
            max_items: in_range(max_items, "max_items", 0, 0xFFFF)?,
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
        session::read(py, &self.inner, tags)
    }

    fn write<'py>(
        &self,
        py: Python<'py>,
        items: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyList>> {
        session::write(py, &self.inner, items)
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

    fn set_socket_timeout(&self, py: Python<'_>, seconds_: Option<f64>) -> PyResult<()> {
        let timeout = seconds(seconds_, "socket_timeout")?;
        py.detach(|| self.inner.set_socket_timeout(timeout)).py()
    }

    fn __str__<'py>(&self, py: Python<'py>) -> Bound<'py, PyString> {
        PyString::new(py, &self.inner.to_string())
    }
}
