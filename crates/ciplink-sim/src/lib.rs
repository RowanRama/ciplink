//! Simulated controllers that speak real EtherNet/IP and CIP, for testing ciplink (and any other driver) in
//! every language without hardware.
//!
//! A [`Simulator`] holds one device: a Logix controller (ControlLogix, CompactLogix or Micro800) with tags,
//! data types, programs and AOIs, or an SLC 500 / MicroLogix with data files. It is configured from JSON
//! ([`Config::from_json`]) or in Rust ([`LogixConfig`], [`SlcConfig`]), and reached three ways:
//!
//! - in memory, through [`Simulator::connector`] (a [`ciplink::transport::Connector`]) or
//!   [`Simulator::transport`], so Rust tests run a driver without sockets;
//! - over TCP, [`Simulator::serve`] on `127.0.0.1:0`, for drivers in other languages;
//! - from the `ciplink-sim` binary: `ciplink-sim --config controller.json --port 0` prints
//!   `listening on 127.0.0.1:PORT`.
//!
//! A separate [`ModbusSim`] simulates a Modbus device (or a gateway with several units) over Modbus TCP, RTU over
//! TCP, or in memory; the binary serves it for a config whose `"kind"` is `"modbus"`.
//!
//! Faults ([`Fault`]) drop or delay replies, answer a tag or service with a status, or refuse connections, and
//! [`Simulator::on_request`] edits the controller between two requests.
//!
//! [`s7plus::S7PlusSimulator`] is a separate device: an S7-1500 style CPU speaking S7comm-plus over TLS,
//! [`s7::S7Simulator`] a classic S7 CPU (S7-300 / S7-400, or an S7-1200 / S7-1500 with PUT/GET) speaking S7comm, and
//! [`opcua::OpcUaSim`] an OPC UA server with a small address space.
//!
//! ```
//! use ciplink_sim::{LogixConfig, Simulator, TagConfig};
//! use serde_json::json;
//!
//! let sim = Simulator::new(LogixConfig::default().with_tag(TagConfig::new("count", "DINT").value(json!(42))))
//!     .expect("config");
//! let server = sim.serve("127.0.0.1:0").expect("bind");
//! assert!(server.port() > 0);
//! assert_eq!(sim.value("count").expect("tag"), json!(42));
//! ```
#![warn(missing_docs)]

mod cip;
mod config;
mod encap;
mod identity;
mod logix;
mod metadata;
mod modbus;
mod model;
pub mod opcua;
mod path;
pub mod s7;
pub mod s7plus;
mod scanner;
mod server;
mod slc;
mod transport;

pub use config::{
    Config, ConfigError, FileConfig, IdentityConfig, LogixConfig, MemberConfig, ModuleConfig,
    NamedConfig, NetworkDeviceConfig, ProgramConfig, SlcConfig, SystemTagConfig, TagConfig,
    TypeConfig,
};
pub use logix::{Logix, MemberLayout, Serviced, TypeLayout};
pub use modbus::{
    Framing, HoleConfig, ModbusData, ModbusFault, ModbusIdentity, ModbusLink, ModbusServer,
    ModbusSim, ModbusSimConfig, UnitConfig, crc16,
};
pub use scanner::{IoRequest, ScanError, Scanner};
pub use server::{Server, UdpServer};
pub use slc::Slc;
pub use transport::SimTransport;

use ciplink::transport::{Connector, Transport};
use ciplink::{CommKind, Error};
use encap::{Device, Inner, Outcome, Session};
use serde_json::Value as Json;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::Duration;

/// A handled request: its session back, what to send and the delay to wait first.
pub(crate) type Answer = (Session, Outcome, Duration);

/// A request frame waiting for [`Simulator::service`], with its connection's session.
struct Job {
    session: Session,
    frame: Vec<u8>,
    answer: mpsc::Sender<Answer>,
}

/// The requests of a deferred simulator, in arrival order.
#[derive(Default)]
pub(crate) struct Deferred {
    queue: Mutex<Queue>,
    count: AtomicUsize,
    /// Signalled when a frame is queued, deferring is switched off or the simulator shuts down.
    changed: Condvar,
}

#[derive(Default)]
struct Queue {
    /// Requests wait for [`Simulator::service`].
    on: bool,
    /// [`Simulator::shutdown`] ran: no request is answered any more.
    closed: bool,
    jobs: VecDeque<Job>,
}

impl Deferred {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues a frame when deferred (the answer comes on the receiver), else gives the session back for the
    /// caller to handle the frame at once. Shut down, the receiver is already disconnected: the connection
    /// closes without an answer.
    pub(crate) fn push(
        &self,
        session: Session,
        frame: &[u8],
    ) -> Result<mpsc::Receiver<Answer>, Session> {
        let mut queue = self.queue();
        if queue.closed {
            return Ok(mpsc::channel().1);
        }
        if !queue.on {
            return Err(session);
        }
        let (answer, receiver) = mpsc::channel();
        queue.jobs.push_back(Job {
            session,
            frame: frame.to_vec(),
            answer,
        });
        self.count.fetch_add(1, Ordering::SeqCst);
        self.changed.notify_all();
        Ok(receiver)
    }

    /// Takes up to `max` queued jobs, oldest first.
    fn take(&self, max: usize) -> Vec<Job> {
        let mut queue = self.queue();
        let n = max.min(queue.jobs.len());
        self.count.fetch_sub(n, Ordering::SeqCst);
        queue.jobs.drain(..n).collect()
    }
}

/// Handles queued jobs with the simulator locked and answers each.
fn answer(inner: &mut Inner, jobs: Vec<Job>) {
    for job in jobs {
        let mut session = job.session;
        let (outcome, delay) = inner.handle(&mut session, &job.frame);
        // the client may have gone: nobody to answer then
        let _ = job.answer.send((session, outcome, delay));
    }
}

/// A fault injected into a simulator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fault {
    /// The replies to the next `n` requests are not sent (the connection stays open).
    DropReplies(u32),
    /// Every reply is sent this late.
    Delay(Duration),
    /// New connections are refused (closed at once over TCP, an error from the connector).
    RefuseConnections,
    /// Every connection open now is closed at its next request (no reply; over TCP the socket closes). New
    /// connections are served as usual. [`Simulator::clear_faults`] does not undo it.
    CloseConnections,
    /// Requests of a tag (its path as `Program:Main.tag[1].member`, or its base tag) are answered with this
    /// general status and extended status.
    TagStatus {
        /// Tag path.
        tag: String,
        /// General status.
        status: u8,
        /// Extended status word.
        ext: Option<u16>,
    },
    /// A service (on a class, or any) is answered with this general status and extended status.
    ServiceStatus {
        /// Service code.
        service: u8,
        /// Class code, None for any.
        class: Option<u32>,
        /// General status.
        status: u8,
        /// Extended status word.
        ext: Option<u16>,
    },
}

impl Fault {
    /// A fault from its JSON form, as the binary's `{"cmd": "fault", "fault": ...}` takes it:
    /// `{"drop_replies": n}`, `{"delay_ms": n}`, `{"refuse_connections": true}`, `{"close_connections": true}`,
    /// `{"tag_status": {"tag", "status", "ext"}}` or `{"service_status": {"service", "class", "status", "ext"}}`
    /// (`class` and `ext` may be null or left out).
    pub fn from_json(spec: &Json) -> Result<Fault, ConfigError> {
        fn field<T: serde::de::DeserializeOwned>(
            spec: &Json,
            name: &str,
        ) -> Result<T, ConfigError> {
            serde_json::from_value(spec.get(name).cloned().unwrap_or(Json::Null))
                .map_err(|e| ConfigError::new(format!("{name}: {e}")))
        }
        let status = |spec: &Json| -> Result<(u8, Option<u16>), ConfigError> {
            Ok((field(spec, "status")?, field(spec, "ext")?))
        };
        if let Some(n) = spec.get("drop_replies") {
            let n = n.as_u64().and_then(|n| u32::try_from(n).ok());
            return Ok(Fault::DropReplies(
                n.ok_or_else(|| ConfigError::new("drop_replies is a count"))?,
            ));
        }
        if let Some(ms) = spec.get("delay_ms") {
            let ms = ms
                .as_u64()
                .ok_or_else(|| ConfigError::new("delay_ms is a count"))?;
            return Ok(Fault::Delay(Duration::from_millis(ms)));
        }
        if spec.get("refuse_connections").is_some() {
            return Ok(Fault::RefuseConnections);
        }
        if spec.get("close_connections").is_some() {
            return Ok(Fault::CloseConnections);
        }
        if let Some(t) = spec.get("tag_status") {
            let (status, ext) = status(t)?;
            return Ok(Fault::TagStatus {
                tag: field(t, "tag")?,
                status,
                ext,
            });
        }
        if let Some(s) = spec.get("service_status") {
            let (status, ext) = status(s)?;
            return Ok(Fault::ServiceStatus {
                service: field(s, "service")?,
                class: field(s, "class")?,
                status,
                ext,
            });
        }
        Err(ConfigError::new(format!("unknown fault {spec}")))
    }
}

/// A simulated device, shared by every connection to it; clones refer to the same device.
#[derive(Clone)]
pub struct Simulator {
    inner: Arc<Mutex<Inner>>,
    deferred: Arc<Deferred>,
}

impl std::fmt::Debug for Simulator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let inner = self.lock();
        let kind = match inner.device {
            Device::Logix(_) => "Logix",
            Device::Slc(_) => "SLC",
        };
        f.debug_struct("Simulator")
            .field("device", &kind)
            .field("requests", &inner.requests)
            .finish()
    }
}

impl Simulator {
    /// A simulator of this device.
    pub fn new(config: impl Into<Config>) -> Result<Self, ConfigError> {
        let device = match config.into() {
            Config::Logix(c) => Device::Logix(Box::new(Logix::new(&c)?)),
            Config::Slc(c) => Device::Slc(Box::new(Slc::new(&c)?)),
        };
        Ok(Simulator {
            inner: Arc::new(Mutex::new(Inner::new(device))),
            deferred: Arc::default(),
        })
    }

    /// A simulator configured from JSON (see [`Config::from_json`]).
    pub fn from_json(text: &str) -> Result<Self, ConfigError> {
        Self::new(Config::from_json(text)?)
    }

    /// A simulator configured from a JSON file.
    pub fn from_file(path: impl AsRef<std::path::Path>) -> Result<Self, ConfigError> {
        Self::new(Config::from_file(path)?)
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A connector for a driver: every `open()` gets a new in-memory connection, whatever host and port.
    pub fn connector(&self) -> Connector {
        let sim = self.clone();
        Box::new(move |host, port, timeout| {
            if sim.lock().faults.refuse_connections {
                return Err(Error::comm(
                    CommKind::Refused,
                    format!("Failed to open socket to {host}:{port}"),
                ));
            }
            Ok(Box::new(SimTransport::new(
                Arc::clone(&sim.inner),
                Arc::clone(&sim.deferred),
                port,
                timeout,
            )) as Box<dyn Transport>)
        })
    }

    /// A new in-memory connection.
    pub fn transport(&self) -> SimTransport {
        SimTransport::new(
            Arc::clone(&self.inner),
            Arc::clone(&self.deferred),
            44818,
            Some(Duration::from_secs(5)),
        )
    }

    /// Serves EtherNet/IP over TCP on `addr`, e.g. `"127.0.0.1:0"` for a free port.
    pub fn serve(&self, addr: &str) -> std::io::Result<Server> {
        Server::start(Arc::clone(&self.inner), Arc::clone(&self.deferred), addr)
    }

    /// Defers requests until [`Simulator::service`], so a test decides when each is answered. Deferred, an
    /// in-memory transport's `send` queues the request and returns at once and its `receive` waits for the
    /// answer (so run such a client on its own thread, not the one calling `service`); a TCP connection
    /// waits too. UDP ListIdentity is still answered at once. Switching it off answers every request
    /// waiting, from the simulator's own memory (a host that lends its own memory to `service` ends with
    /// [`Simulator::shutdown`] instead).
    pub fn set_deferred(&self, on: bool) {
        let mut inner = self.lock();
        let jobs = {
            let mut queue = self.deferred.queue();
            queue.on = on;
            self.deferred.count.store(0, Ordering::SeqCst);
            queue.jobs.drain(..).collect()
        };
        self.deferred.changed.notify_all();
        answer(&mut inner, jobs);
    }

    /// Requests wait for [`Simulator::service`] (see [`Simulator::set_deferred`]).
    pub fn is_deferred(&self) -> bool {
        self.deferred.queue().on
    }

    /// Some request waits for [`Simulator::service`].
    pub fn pending(&self) -> bool {
        self.deferred.count.load(Ordering::SeqCst) > 0
    }

    /// Waits until some request waits for [`Simulator::service`], at most `timeout` (None: no limit), and
    /// says whether one does. It returns false at once when the simulator is not deferring or is shut down,
    /// and early when either happens while it waits.
    pub fn wait_pending(&self, timeout: Option<Duration>) -> bool {
        let waiting = |q: &mut Queue| q.jobs.is_empty() && q.on && !q.closed;
        let queue = self.deferred.queue();
        let changed = &self.deferred.changed;
        let queue = match timeout {
            None => changed
                .wait_while(queue, waiting)
                .unwrap_or_else(PoisonError::into_inner),
            Some(timeout) => {
                changed
                    .wait_timeout_while(queue, timeout, waiting)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0
            }
        };
        !queue.jobs.is_empty()
    }

    /// Stops answering, for good: every request waiting for [`Simulator::service`] is dropped without an
    /// answer, and every later request, deferred or not, on any connection, too. The connection of a dropped
    /// request closes (over TCP the socket closes, in memory `receive` fails), so a client never gets an
    /// answer from the simulator's own memory after a host that lent its memory to `service` stops (as
    /// `set_deferred(false)` would give it). This is done under one lock, so no request slips in between.
    /// UDP ListIdentity is still answered until its [`UdpServer`] is dropped; drop the servers after this.
    /// A `service` call already running finishes with the memory it was lent.
    pub fn shutdown(&self) {
        let jobs = {
            let mut queue = self.deferred.queue();
            queue.closed = true;
            self.deferred.count.store(0, Ordering::SeqCst);
            std::mem::take(&mut queue.jobs)
        };
        self.deferred.changed.notify_all();
        // dropping a job drops its answer's sender: its connection sees the request fail
        drop(jobs);
    }

    /// Answers up to `max_frames` waiting requests, oldest first, with `mem` lent as the Logix memory (it
    /// must be [`Logix::memory_len`] long), and reports what they wrote and any clock set. A request hook
    /// runs as usual and must not panic here.
    pub fn service(&self, mem: &mut Vec<u8>, max_frames: usize) -> Result<Serviced, ConfigError> {
        let mut inner = self.lock();
        let Device::Logix(logix) = &mut inner.device else {
            return Err(ConfigError::new("only a Logix controller is serviced"));
        };
        logix.swap_memory(mem)?;
        logix.serviced = Some(Serviced::default());
        let jobs = self.deferred.take(max_frames);
        let requests = u32::try_from(jobs.len()).unwrap_or(u32::MAX);
        let mut answered = Vec::with_capacity(jobs.len());
        for job in jobs {
            let mut session = job.session;
            let (outcome, delay) = inner.handle(&mut session, &job.frame);
            answered.push((job.answer, (session, outcome, delay)));
        }
        let mut serviced = Serviced::default();
        if let Device::Logix(logix) = &mut inner.device {
            serviced = logix.serviced.take().unwrap_or_default();
            // a download from a hook can change the length: the lent memory comes back either way
            std::mem::swap(&mut logix.mem.bytes, mem);
        }
        drop(inner);
        for (to, answer) in answered {
            let _ = to.send(answer);
        }
        serviced.requests = requests;
        Ok(serviced)
    }

    /// Sets the identity status word (mode and major fault bits) and the ListIdentity state byte, as a
    /// controller's change with its mode.
    pub fn set_identity_status(&self, status: u16, state: u8) {
        let mut inner = self.lock();
        let identity = match &mut inner.device {
            Device::Logix(l) => &mut l.identity,
            Device::Slc(s) => &mut s.identity,
        };
        identity.status = status;
        identity.state = state;
    }

    /// Answers ListIdentity over UDP on `addr`, e.g. `"127.0.0.1:44818"`.
    pub fn serve_udp(&self, addr: &str) -> std::io::Result<UdpServer> {
        UdpServer::start(Arc::clone(&self.inner), addr)
    }

    /// Runs `f` on the Logix controller (edits, values), None for an SLC.
    ///
    /// `f` runs with the simulator locked: it must not call this simulator's methods (that deadlocks), and
    /// every connection waits for it.
    pub fn with_logix<R>(&self, f: impl FnOnce(&mut Logix) -> R) -> Option<R> {
        match &mut self.lock().device {
            Device::Logix(logix) => Some(f(logix)),
            Device::Slc(_) => None,
        }
    }

    /// Runs `f` on the SLC, None for a Logix controller. Like [`Simulator::with_logix`], `f` must not call
    /// this simulator's methods.
    pub fn with_slc<R>(&self, f: impl FnOnce(&mut Slc) -> R) -> Option<R> {
        match &mut self.lock().device {
            Device::Slc(slc) => Some(f(slc)),
            Device::Logix(_) => None,
        }
    }

    /// The value of a Logix tag path (`Program:Main.tag[1].member`) or an SLC element (`N7:0`) as JSON.
    pub fn value(&self, path: &str) -> Result<Json, ConfigError> {
        match &self.lock().device {
            Device::Logix(logix) => logix.value(path),
            Device::Slc(slc) => slc.value(path),
        }
    }

    /// Sets the value of a Logix tag path or an SLC element from JSON.
    pub fn set_value(&self, path: &str, value: &Json) -> Result<(), ConfigError> {
        match &mut self.lock().device {
            Device::Logix(logix) => logix.set_value(path, value),
            Device::Slc(slc) => slc.set_value(path, value),
        }
    }

    /// Injects a fault; several can be active at once.
    pub fn inject(&self, fault: Fault) {
        let mut inner = self.lock();
        let inner = &mut *inner;
        let faults = &mut inner.faults;
        match fault {
            Fault::DropReplies(n) => faults.drop_replies = faults.drop_replies.saturating_add(n),
            Fault::Delay(delay) => faults.delay = delay,
            Fault::RefuseConnections => faults.refuse_connections = true,
            Fault::CloseConnections => inner.epoch += 1,
            Fault::TagStatus { tag, status, ext } => {
                faults.tags.push((tag, status, ext.into_iter().collect()))
            }
            Fault::ServiceStatus {
                service,
                class,
                status,
                ext,
            } => faults
                .services
                .push((service, class, status, ext.into_iter().collect())),
        }
    }

    /// Removes every fault.
    pub fn clear_faults(&self) {
        self.lock().faults = Default::default();
    }

    /// Calls `hook` before each request with the controller and the request's index (from 0, counting every
    /// encapsulation frame), e.g. to change the tag table between two requests. Replaces an earlier hook.
    ///
    /// The hook runs with the simulator locked, so it edits through the `&mut Logix` it is given and must not
    /// call this simulator's methods (that deadlocks). A hook that panics ends that request (over TCP the
    /// connection closes, in memory the panic reaches the caller of `send`) and the simulator stays usable.
    pub fn on_request(&self, hook: impl FnMut(&mut Logix, u64) + Send + 'static) {
        self.lock().hook = Some(Box::new(hook));
    }

    /// Removes the request hook.
    pub fn clear_hook(&self) {
        self.lock().hook = None;
    }

    /// The number of requests (encapsulation frames) received so far.
    pub fn requests(&self) -> u64 {
        self.lock().requests
    }

    /// Starts or stops keeping every request frame received (see [`Simulator::take_received`]).
    pub fn record(&self, on: bool) {
        let mut inner = self.lock();
        inner.recording = on;
        if !on {
            inner.log.clear();
        }
    }

    /// The request frames received since recording started or the last call, in order.
    pub fn take_received(&self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.lock().log)
    }
}
