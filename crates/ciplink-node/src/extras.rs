//! The trend, the tag server and the adapter: the native objects besides drivers.

use ciplink::adapter::{Adapter, AdapterConfig, AdapterIdentity, Assembly, ConnectionInfo, Event};
use ciplink::logix::trend::Trend;
use napi::bindgen_prelude::{Buffer, Object, PromiseRaw};
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};
use napi::{Env, Result, Status};
use napi_derive::napi;
use serde_json::{Value as Json, json};
use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::value::Out;
use crate::{blocking, core_err, invalid, tagged};

// ------------------------------------------------------------------------------------------------ trend

/// A running controller-side trend (Logix), from `NativeDriver.trend`.
#[napi]
pub struct NativeTrend {
    trend: Arc<Trend>,
}

impl NativeTrend {
    pub(crate) fn new(trend: Trend) -> Self {
        NativeTrend {
            trend: Arc::new(trend),
        }
    }
}

/// One sample of every pen of a trend.
pub struct Sample(ciplink::logix::trend::TrendSample);

impl napi::bindgen_prelude::TypeName for Sample {
    fn type_name() -> &'static str {
        "TrendSample"
    }

    fn value_type() -> napi::ValueType {
        napi::ValueType::Object
    }
}

impl napi::bindgen_prelude::ToNapiValue for Sample {
    unsafe fn to_napi_value(env: napi::sys::napi_env, val: Self) -> Result<napi::sys::napi_value> {
        let s = val.0;
        let mut o = Object::new(&Env::from_raw(env))?;
        o.set("timestampUs", s.timestamp_us as f64)?;
        o.set("elapsedUs", s.elapsed_us as f64)?;
        o.set("values", s.values.into_iter().map(Out).collect::<Vec<_>>())?;
        // SAFETY: a value of this env.
        unsafe { Object::to_napi_value(env, o) }
    }
}

#[napi]
impl NativeTrend {
    /// `{pens: [{tag, type}], periodUs, startTimeUs, running, received, dropped, error}`. No I/O.
    #[napi(ts_return_type = "any")]
    pub fn info(&self) -> Json {
        let t = &self.trend;
        let pens: Vec<Json> = t
            .pens()
            .iter()
            .map(|p| json!({"tag": p.tag, "type": p.data_type}))
            .collect();
        json!({
            "pens": pens,
            "periodUs": t.period().as_micros() as u64,
            "startTimeUs": t.start_time_us(),
            "running": t.running(),
            "received": t.received(),
            "dropped": t.dropped(),
            "error": t.error().map(|e| e.to_string()),
        })
    }

    /// Takes the samples uploaded since the last read, oldest first; once the trend failed and every sample was
    /// taken, throws its error. No I/O.
    #[napi(ts_return_type = "Array<TrendSample>")]
    pub fn read(&self) -> Result<Vec<Sample>> {
        let samples = self.trend.read().map_err(core_err)?;
        Ok(samples.into_iter().map(Sample).collect())
    }

    /// Stops the trend and waits for its cleanup.
    #[napi(ts_return_type = "Promise<void>")]
    pub fn close<'e>(&self, env: &'e Env) -> Result<PromiseRaw<'e, ()>> {
        let trend = Arc::clone(&self.trend);
        blocking(env, move || trend.close().map_err(core_err))
    }
}

// ------------------------------------------------------------------------------------------------ tag server

/// A tag server (ciplink-server) running in this process.
#[napi]
pub struct NativeServer {
    handle: Arc<Mutex<Option<ciplink_server::ServerHandle>>>,
    address: String,
}

/// Starts the tag server of a config file (the TOML of `ciplink-server run --config`); `mock` serves simulated
/// values, `host` and `port` override the config's (port 0 picks a free one).
#[napi(ts_return_type = "Promise<NativeServer>")]
pub fn start_server(
    env: &Env,
    config_path: String,
    mock: bool,
    host: Option<String>,
    port: Option<u32>,
) -> Result<PromiseRaw<'_, NativeServer>> {
    let port = port
        .map(|p| u16::try_from(p).map_err(|_| invalid("the port must be 0 to 65535")))
        .transpose()?;
    blocking(env, move || {
        let mut config =
            ciplink_server::load_config(std::path::Path::new(&config_path)).map_err(invalid)?;
        if let Some(host) = host {
            config.host = host;
        }
        if let Some(port) = port {
            config.port = port;
        }
        let handle = ciplink_server::ServerHandle::start(config, ciplink_server::factory(mock))
            .map_err(|e| tagged("comm", Some(ciplink::CommKind::Connect), e))?;
        Ok(NativeServer {
            address: handle.addr().to_string(),
            handle: Arc::new(Mutex::new(Some(handle))),
        })
    })
}

#[napi]
impl NativeServer {
    /// The address the server listens on, e.g. "127.0.0.1:8765".
    #[napi(getter)]
    pub fn address(&self) -> String {
        self.address.clone()
    }

    /// Stops the server and waits for it: pressed momentary buttons are released, the PLC connections closed and
    /// the audit log flushed. A second stop does nothing.
    #[napi(ts_return_type = "Promise<void>")]
    pub fn stop<'e>(&self, env: &'e Env) -> Result<PromiseRaw<'e, ()>> {
        let handle = Arc::clone(&self.handle);
        blocking(env, move || {
            let taken = handle.lock().unwrap_or_else(PoisonError::into_inner).take();
            match taken {
                Some(h) => h.stop().map_err(|e| tagged("comm", None, e)),
                None => Ok(()),
            }
        })
    }
}

// ------------------------------------------------------------------------------------------------ adapter

/// The setup of an adapter: ciplink as an EtherNet/IP I/O device a Logix controller owns. Durations in
/// milliseconds; absent fields default.
#[napi(object, js_name = "AdapterConfig")]
pub struct AdapterConfigJs {
    /// Input assemblies (T->O, produced to the controller): instance to size in bytes.
    pub inputs: Option<HashMap<String, u32>>,
    /// Output assemblies (O->T, consumed from the controller): instance to size in bytes.
    pub outputs: Option<HashMap<String, u32>>,
    /// Configuration assemblies, sent by the controller with the Forward Open: instance to size in bytes.
    pub configs: Option<HashMap<String, u32>>,
    /// ODVA vendor ID. 0 (the default) is a placeholder: a device shipped with an EDS needs its vendor's own ID.
    pub vendor_id: Option<u32>,
    /// Device type, by default 0x2B (generic device, keyable).
    pub device_type: Option<u32>,
    /// Product code, by default 1.
    pub product_code: Option<u32>,
    /// Major and minor revision, by default [1, 1].
    pub revision: Option<Vec<u32>>,
    /// Serial number.
    pub serial: Option<u32>,
    /// Product name: ASCII, at most 32 characters.
    pub product_name: Option<String>,
    /// The application's name, shown by device browsers next to the ciplink badge.
    pub app_name: Option<String>,
    /// The application's version.
    pub app_version: Option<String>,
    /// The EDS served by the File object, so "Upload EDS from device" works.
    pub eds: Option<Buffer>,
    /// The EDS file name the File object reports.
    pub eds_name: Option<String>,
    /// The local IPv4 address to listen on, "0.0.0.0" (the default) for all.
    pub bind: Option<String>,
    /// TCP and UDP port of explicit messages and ListIdentity (44818); 0 picks a free one.
    pub port: Option<u32>,
    /// UDP port of class 1 I/O (2222); 0 picks a free one.
    pub io_port: Option<u32>,
    /// The shortest RPI accepted, ms (2).
    pub rpi_min: Option<f64>,
    /// The longest RPI accepted, ms (3200).
    pub rpi_max: Option<f64>,
    /// The O->T connection point of input-only connections (238).
    pub input_only_heartbeat: Option<u32>,
    /// The O->T connection point of listen-only connections (237).
    pub listen_only_heartbeat: Option<u32>,
    /// Most TCP sessions served at once (64).
    pub max_sessions: Option<u32>,
    /// A TCP session silent this long (ms) is closed; 0 never closes one. Default 120000.
    pub idle_timeout: Option<f64>,
}

fn small<T: TryFrom<u32>>(v: Option<u32>, default: T, what: &str) -> Result<T> {
    match v {
        None => Ok(default),
        Some(n) => T::try_from(n).map_err(|_| invalid(format!("{what} {n} is out of range"))),
    }
}

fn ms(v: Option<f64>, default: Duration, what: &str) -> Result<Duration> {
    match v {
        None => Ok(default),
        Some(ms) => Duration::try_from_secs_f64(ms / 1000.0)
            .map_err(|_| invalid(format!("{what} must be milliseconds >= 0"))),
    }
}

fn assemblies(
    map: Option<HashMap<String, u32>>,
    what: &str,
    make: fn(u32, usize) -> Assembly,
) -> Result<Vec<Assembly>> {
    let mut out = Vec::new();
    for (instance, size) in map.unwrap_or_default() {
        let instance: u32 = instance
            .parse()
            .map_err(|_| invalid(format!("{what}: {instance:?} is not an instance number")))?;
        out.push(make(instance, size as usize));
    }
    out.sort_by_key(|a| a.instance);
    Ok(out)
}

fn adapter_config(c: AdapterConfigJs) -> Result<AdapterConfig> {
    let d = AdapterConfig::default();
    let id = AdapterIdentity::default();
    let revision = match c.revision.as_deref() {
        None => id.revision,
        Some([major, minor]) => (
            small(Some(*major), 0u8, "revision")?,
            small(Some(*minor), 0u8, "revision")?,
        ),
        Some(_) => return Err(invalid("revision must be [major, minor]")),
    };
    let mut all = assemblies(c.inputs, "inputs", Assembly::input)?;
    all.extend(assemblies(c.outputs, "outputs", Assembly::output)?);
    all.extend(assemblies(c.configs, "configs", Assembly::config)?);
    let bind = c.bind.unwrap_or_else(|| "0.0.0.0".into());
    let bind: Ipv4Addr = bind
        .parse()
        .map_err(|_| invalid(format!("bind {bind:?} is not an IPv4 address")))?;
    let idle_timeout = match c.idle_timeout {
        None => d.idle_timeout,
        Some(t) => Some(ms(Some(t), Duration::ZERO, "idleTimeout")?).filter(|t| !t.is_zero()),
    };
    Ok(AdapterConfig {
        identity: AdapterIdentity {
            vendor_id: small(c.vendor_id, id.vendor_id, "vendorId")?,
            device_type: small(c.device_type, id.device_type, "deviceType")?,
            product_code: small(c.product_code, id.product_code, "productCode")?,
            revision,
            serial: c.serial.unwrap_or(id.serial),
            product_name: c.product_name.unwrap_or(id.product_name),
        },
        assemblies: all,
        input_only_heartbeat: c.input_only_heartbeat.unwrap_or(d.input_only_heartbeat),
        listen_only_heartbeat: c.listen_only_heartbeat.unwrap_or(d.listen_only_heartbeat),
        eds: c.eds.map(|b| b.to_vec()),
        eds_name: c.eds_name.unwrap_or(d.eds_name),
        app_name: c.app_name.unwrap_or(d.app_name),
        app_version: c.app_version.unwrap_or(d.app_version),
        bind,
        port: small(c.port, d.port, "port")?,
        io_port: small(c.io_port, d.io_port, "ioPort")?,
        rpi_min: ms(c.rpi_min, d.rpi_min, "rpiMin")?,
        rpi_max: ms(c.rpi_max, d.rpi_max, "rpiMax")?,
        mac: d.mac,
        max_sessions: c.max_sessions.map_or(d.max_sessions, |n| n as usize),
        idle_timeout,
    })
}

fn connection_json(c: &ConnectionInfo) -> Json {
    json!({
        "kind": c.kind.as_str(),
        "originator": c.originator.to_string(),
        "oTRpi": c.o_t_rpi.as_secs_f64() * 1000.0,
        "tORpi": c.t_o_rpi.as_secs_f64() * 1000.0,
        "input": c.input,
        "inputSize": c.input_size,
        "output": c.output,
        "outputSize": c.output_size,
        "multicast": c.multicast,
        "oTId": c.o_t_id,
        "tOId": c.t_o_id,
    })
}

fn event_json(e: &Event) -> Json {
    match e {
        Event::Opened(c) => json!({"event": "opened", "connection": connection_json(c)}),
        Event::Closed(c) => json!({"event": "closed", "connection": connection_json(c)}),
        Event::TimedOut(c) => json!({"event": "timed_out", "connection": connection_json(c)}),
        Event::Config { instance, data } => {
            json!({"event": "config", "instance": instance, "data": data})
        }
        Event::Output { instance } => json!({"event": "output", "instance": instance}),
    }
}

/// The longest the event thread waits in the core before it looks whether the adapter was stopped.
const SLICE: Duration = Duration::from_millis(100);

type Shared = Arc<Mutex<Option<Arc<Adapter>>>>;

/// A running adapter.
#[napi]
pub struct NativeAdapter {
    adapter: Shared,
    address: String,
    io_address: String,
}

type EventFn = ThreadsafeFunction<Json, (), Json, Status, false>;

/// Starts an adapter: binds its ports and starts its I/O threads. `callback` gets each event (`{event, ...}`) on
/// the JavaScript thread, then `{end: true}` once the adapter stops; it keeps the process alive until then.
#[napi(ts_args_type = "config: AdapterConfig, callback: (event: any) => void")]
pub fn start_adapter(config: AdapterConfigJs, callback: EventFn) -> Result<NativeAdapter> {
    let adapter = Arc::new(Adapter::start(adapter_config(config)?).map_err(core_err)?);
    let address = adapter.addr().to_string();
    let io_address = adapter.io_addr().to_string();
    let shared: Shared = Arc::new(Mutex::new(Some(adapter)));
    let events = Arc::clone(&shared);
    std::thread::Builder::new()
        .name("ciplink-node-adapter".into())
        .spawn(move || {
            loop {
                // the adapter is held for one slice at a time, so stop can take it
                let held = events
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone();
                let Some(adapter) = held else { break };
                if let Some(e) = adapter.next_event(Some(SLICE)) {
                    callback.call(event_json(&e), ThreadsafeFunctionCallMode::NonBlocking);
                }
            }
            callback.call(
                json!({"end": true}),
                ThreadsafeFunctionCallMode::NonBlocking,
            );
        })
        .map_err(crate::internal)?;
    Ok(NativeAdapter {
        adapter: shared,
        address,
        io_address,
    })
}

impl NativeAdapter {
    fn get(&self) -> Result<Arc<Adapter>> {
        self.adapter
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(|| invalid("the adapter is stopped"))
    }
}

#[napi]
impl NativeAdapter {
    /// "ip:port" of explicit messages and ListIdentity.
    #[napi(getter)]
    pub fn address(&self) -> String {
        self.address.clone()
    }

    /// "ip:port" of class 1 I/O.
    #[napi(getter)]
    pub fn io_address(&self) -> String {
        self.io_address.clone()
    }

    /// Sets an input assembly's data, sent in the next T->O packets; shorter data leaves the rest zero.
    #[napi]
    pub fn set_input(&self, instance: u32, data: Buffer) -> Result<()> {
        self.get()?.set_input(instance, &data).map_err(core_err)
    }

    /// An input assembly's current data.
    #[napi]
    pub fn input(&self, instance: u32) -> Result<Buffer> {
        Ok(self.get()?.input(instance).map_err(core_err)?.into())
    }

    /// An output assembly's latest data and the controller's run bit: `{data, run}`.
    #[napi(ts_return_type = "{ data: Buffer, run: boolean }")]
    pub fn output(&self, env: &Env, instance: u32) -> Result<Object<'_>> {
        let output = self.get()?.output(instance).map_err(core_err)?;
        let mut o = Object::new(env)?;
        o.set("data", Buffer::from(output.data))?;
        o.set("run", output.run)?;
        Ok(o)
    }

    /// A configuration assembly's data, as the last Forward Open with data sent it.
    #[napi]
    pub fn config(&self, instance: u32) -> Result<Buffer> {
        Ok(self.get()?.config(instance).map_err(core_err)?.into())
    }

    /// The open class 1 connections.
    #[napi(ts_return_type = "Array<any>")]
    pub fn connections(&self) -> Result<Json> {
        Ok(Json::Array(
            self.get()?
                .connections()
                .iter()
                .map(connection_json)
                .collect(),
        ))
    }

    /// Sets the application's status text that device browsers show, e.g. "station 2".
    #[napi]
    pub fn set_detail(&self, detail: String) -> Result<()> {
        self.get()?.set_detail(&detail);
        Ok(())
    }

    /// I/O timing counters: `{produced, late, maxLate}` (maxLate in ms).
    #[napi(ts_return_type = "{ produced: number, late: number, maxLate: number }")]
    pub fn stats(&self) -> Result<Json> {
        let s = self.get()?.stats();
        Ok(
            json!({"produced": s.produced, "late": s.late, "maxLate": s.max_late.as_secs_f64() * 1000.0}),
        )
    }

    /// Stops the adapter and waits for it; the event callback then gets `{end: true}`. A second stop does
    /// nothing.
    #[napi(ts_return_type = "Promise<void>")]
    pub fn stop<'e>(&self, env: &'e Env) -> Result<PromiseRaw<'e, ()>> {
        let shared = Arc::clone(&self.adapter);
        blocking(env, move || {
            let taken = shared.lock().unwrap_or_else(PoisonError::into_inner).take();
            let Some(mut adapter) = taken else {
                return Ok(());
            };
            // the event thread lets go within a slice
            loop {
                match Arc::try_unwrap(adapter) {
                    Ok(a) => {
                        a.stop();
                        return Ok(());
                    }
                    Err(still_shared) => {
                        adapter = still_shared;
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
            }
        })
    }
}
