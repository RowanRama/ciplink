//! The OPC UA client for Python (`ciplink.OpcUaDriver`'s core).

use std::path::PathBuf;
use std::time::Duration;

use ciplink::opcua::{OpcUaDriver, OpcUaNode, OpcUaOptions, SecurityMode, SecurityPolicy};
use ciplink::prelude::*;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

use crate::session::{self, PySubscription};
use crate::{IntoPy, pairs, sync_log_level, tag_results, write_items, written_results};

fn node_dict<'py>(py: Python<'py>, n: &OpcUaNode) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("node_id", &n.node_id)?;
    d.set_item("browse_name", &n.browse_name)?;
    d.set_item("display_name", &n.display_name)?;
    d.set_item("node_class", &n.node_class)?;
    d.set_item("data_type", &n.data_type)?;
    Ok(d)
}

/// The OPC UA client (`ciplink.OpcUaDriver`'s core).
#[pyclass(frozen, module = "ciplink._core", name = "OpcUaDriver")]
pub(crate) struct PyOpcUaDriver {
    inner: OpcUaDriver,
}

// as for the other drivers: stopping the session joins threads that may be waiting for the GIL
impl Drop for PyOpcUaDriver {
    fn drop(&mut self) {
        Python::attach(|py| py.detach(|| self.inner.stop()));
    }
}

#[pymethods]
impl PyOpcUaDriver {
    #[new]
    #[pyo3(signature = (url, security_policy="None", security_mode="None", username=None, password=None,
                        certificate_path=None, private_key_path=None, pki_dir=None, trust_server_certs=true,
                        timeout=10.0, reconnect=true, keep_alive=Some(30.0), max_queue=None,
                        request_deadline=None, hex_dump=false))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        url: &str,
        security_policy: &str,
        security_mode: &str,
        username: Option<String>,
        password: Option<String>,
        certificate_path: Option<PathBuf>,
        private_key_path: Option<PathBuf>,
        pki_dir: Option<PathBuf>,
        trust_server_certs: bool,
        timeout: f64,
        reconnect: bool,
        keep_alive: Option<f64>,
        max_queue: Option<usize>,
        request_deadline: Option<f64>,
        hex_dump: bool,
    ) -> PyResult<Self> {
        if !(timeout.is_finite() && timeout > 0.0) {
            return Err(PyValueError::new_err(
                "timeout must be a positive number of seconds",
            ));
        }
        let options = OpcUaOptions::default()
            .with_security(
                security_policy.parse::<SecurityPolicy>().py()?,
                security_mode.parse::<SecurityMode>().py()?,
            )
            .with_user(username, password)
            .with_certificate(certificate_path, private_key_path)
            .with_pki_dir(pki_dir)
            .with_trust_server_certs(trust_server_certs)
            .with_timeout(Duration::from_secs_f64(timeout));
        let session = session::with_limits(
            session::session_options(reconnect, keep_alive)?,
            max_queue,
            request_deadline,
            hex_dump,
        )?;
        Ok(PyOpcUaDriver {
            inner: OpcUaDriver::with_session(url, options, session).py()?,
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

    #[getter]
    fn url(&self) -> &str {
        self.inner.url()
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

    /// The children of `node` as a list of dicts.
    #[pyo3(signature = (node="i=85"))]
    fn browse<'py>(&self, py: Python<'py>, node: &str) -> PyResult<Bound<'py, PyList>> {
        sync_log_level(py);
        let nodes = py.detach(|| self.inner.browse(node)).py()?;
        let items = nodes
            .iter()
            .map(|n| node_dict(py, n))
            .collect::<PyResult<Vec<_>>>()?;
        PyList::new(py, items)
    }

    fn __str__(&self, py: Python<'_>) -> String {
        py.detach(|| self.inner.to_string())
    }
}
