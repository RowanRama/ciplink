//! The methods the drivers share, written once: [`Driver`] for every driver on a [session](crate::session)
//! (Logix, SLC, Modbus, S7comm-plus, classic S7, OPC UA) and [`Cip`] for the CIP drivers (`CipDriver`, Logix, SLC).
//!
//! Bring them into scope with `use ciplink::prelude::*;`. A driver implements only what differs: where its
//! session is, how [`connected`](Driver::connected) is read without waiting, and for [`Cip`] how a call reaches
//! its CIP connection.

use std::time::Duration;

use crate::browse::{AppInfo, Node, PortInfo, Scan};
use crate::cip::{CipConnection, GenericMessage, GenericReply, TagResult};
use crate::identity::ModuleIdentity;
use crate::session::{
    ConnectionCallback, ConnectionState, Handle, Protocol, Session, SessionStats, SubscribeOptions,
    Subscription,
};
use crate::{Result, Value};

mod sealed {
    use super::*;

    /// A driver's session with its protocol type erased: what [`Driver`]'s default methods call.
    pub trait SessionCore: Send + Sync {
        fn open(&self) -> Handle<bool>;
        fn close(&self) -> Result<()>;
        fn stop(&self);
        fn state(&self) -> ConnectionState;
        fn stats(&self) -> SessionStats;
        fn reset_stats(&self);
        fn set_connection_callback(&self, callback: Option<ConnectionCallback>);
        fn read(&self, tags: &[&str]) -> Handle<Vec<TagResult>>;
        fn write(&self, items: &[(&str, Value)]) -> Handle<Vec<TagResult>>;
        fn subscribe(&self, tags: &[&str], options: SubscribeOptions) -> Result<Subscription>;
    }

    /// How a [`Cip`] driver's calls reach its CIP connection: what [`Cip`]'s default methods call. Sealed, so
    /// callers outside the crate can neither call nor implement it.
    pub trait CipHooks {
        /// Runs `f` with the CIP connection, in the driver's order of requests.
        fn with_connection<R: Send + 'static>(
            &self,
            f: impl FnOnce(&mut CipConnection) -> Result<R> + Send + 'static,
        ) -> Result<R>;

        /// Changes the CIP connection without I/O (after the request in flight).
        fn update_connection<R>(&self, f: impl FnOnce(&mut CipConnection) -> R) -> R;
    }
}

pub(crate) use sealed::{CipHooks, SessionCore};

impl<P: Protocol> SessionCore for Session<P> {
    fn open(&self) -> Handle<bool> {
        Session::open(self)
    }
    fn close(&self) -> Result<()> {
        Session::close(self)
    }
    fn stop(&self) {
        Session::stop(self);
    }
    fn state(&self) -> ConnectionState {
        Session::state(self)
    }
    fn stats(&self) -> SessionStats {
        Session::stats(self)
    }
    fn reset_stats(&self) {
        Session::reset_stats(self);
    }
    fn set_connection_callback(&self, callback: Option<ConnectionCallback>) {
        Session::set_connection_callback(self, callback);
    }
    fn read(&self, tags: &[&str]) -> Handle<Vec<TagResult>> {
        Session::read(self, tags)
    }
    fn write(&self, items: &[(&str, Value)]) -> Handle<Vec<TagResult>> {
        Session::write(self, items)
    }
    fn subscribe(&self, tags: &[&str], options: SubscribeOptions) -> Result<Subscription> {
        Session::subscribe(self, tags, options)
    }
}

/// A driver on a [session](crate::session): open and close, reads and writes (blocking or async),
/// subscriptions, the connection state and its diagnostics. Implemented by `LogixDriver`, `SlcDriver`,
/// `ModbusDriver`, `S7PlusDriver`, `S7Driver` and `OpcUaDriver` (feature `opcua`); what a tag name or an open means for each is on the driver's own page.
///
/// Every call runs on the driver's session thread, in queue order. The driver is thread-safe; callbacks run on
/// its callback thread, never on the session thread.
pub trait Driver {
    /// The driver's session. Not for callers: the trait's methods use it.
    #[doc(hidden)]
    fn session(&self) -> &dyn SessionCore;

    /// True while the link is up (a CIP session registered, a Modbus socket or serial port held, an S7comm-plus
    /// session open). Never waits for a request or a reconnect.
    fn connected(&self) -> bool;

    /// Opens the link and runs the protocol's setup (the driver's page says what that reads); Ok(false) if the
    /// target refused the connection or session. A failed setup closes the link and is returned. During a
    /// reconnect it tries at once; success ends the outage.
    fn open(&self) -> Result<bool> {
        self.session().open().wait()
    }

    /// Closes the link (with the protocol's closing requests). Requests still queued fail with
    /// `CommError("driver closed")`, subscriptions end and reconnecting stops; the request in flight finishes
    /// first. The driver can be opened again. Do not call it while holding a lock one of this driver's callbacks
    /// waits for.
    fn close(&self) -> Result<()> {
        self.session().close()
    }

    /// Stops the session and callback threads and fails pending requests without closing the link (what drop
    /// does); reconnecting stops and subscriptions end. Every callback already queued runs before it returns
    /// (unless called from a callback). The next request starts the session thread again.
    fn stop(&self) {
        self.session().stop();
    }

    /// Where the link is: closed, connected, or reconnecting in the background. Never blocks on I/O.
    fn connection_state(&self) -> ConnectionState {
        self.session().state()
    }

    /// The connection diagnostics: request, reply, error and timeout counts, reconnects, round trips, the queue
    /// and the last error (see [`SessionStats`]). Never waits for I/O.
    fn stats(&self) -> SessionStats {
        self.session().stats()
    }

    /// Zeroes the counters of [`stats`](Self::stats) and forgets the last error and reconnect cause.
    fn reset_stats(&self) {
        self.session().reset_stats();
    }

    /// Sets (or with None removes) the callback told of connection changes (connected, disconnected,
    /// reconnecting), on the driver's callback thread. Once this returns, the old callback is not running
    /// and will not be called again, unless this is called from the callback thread.
    fn set_connection_callback(&self, callback: Option<ConnectionCallback>) {
        self.session().set_connection_callback(callback);
    }

    /// Reads tags (or addresses): one result per tag, in order; a tag that fails has its error in its result.
    /// Err only when the whole call failed (a lost link is a CommError).
    fn read(&self, tags: &[&str]) -> Result<Vec<TagResult>> {
        self.read_async(tags).wait()
    }

    /// [`read`](Self::read) without waiting: the handle completes on the session thread. Reads queued together,
    /// from any thread, are sent as one read where the protocol allows it.
    fn read_async(&self, tags: &[&str]) -> Handle<Vec<TagResult>> {
        self.session().read(tags)
    }

    /// Writes (tag, value) pairs, in order: one result per item (its value is the value given). Err only when the
    /// whole call failed. Writes are never retried.
    fn write(&self, items: &[(&str, Value)]) -> Result<Vec<TagResult>> {
        self.write_async(items).wait()
    }

    /// [`write`](Self::write) without waiting. Writes run in queue order and are never merged or sent again.
    fn write_async(&self, items: &[(&str, Value)]) -> Handle<Vec<TagResult>> {
        self.session().write(items)
    }

    /// Reads `tags` every `options.interval` (packed with the other reads where the protocol allows it) and
    /// delivers those that changed (see [`Subscription`]). Errors for no tags or a zero interval; no I/O here.
    fn subscribe(&self, tags: &[&str], options: SubscribeOptions) -> Result<Subscription> {
        self.session().subscribe(tags, options)
    }
}

/// The CIP connection's settings and services: connection size, socket timeout, generic and raw messages, module
/// identity and browsing. Implemented by `CipDriver` (calls take the connection's lock) and by `LogixDriver` and
/// `SlcDriver` (calls run on the session thread, in queue order).
pub trait Cip: sealed::CipHooks {
    /// Maximum connected message size. A driver on a session answers as of the latest request or setter,
    /// without waiting for I/O.
    fn connection_size(&self) -> u16;

    /// The socket timeout: the time each reply has to arrive whole (None waits forever). A driver on a session
    /// answers without waiting for I/O.
    fn socket_timeout(&self) -> Option<Duration>;

    /// Sets the connection size used by the next Forward Open.
    fn set_connection_size(&self, size: u16) -> Result<()> {
        self.update_connection(|conn| conn.set_connection_size(size))
    }

    /// Sets the socket timeout, of the open connection too; None waits forever.
    fn set_socket_timeout(&self, timeout: Option<Duration>) -> Result<()> {
        self.update_connection(|conn| conn.set_socket_timeout(timeout))
    }

    /// Sends a generic CIP message; see [`CipConnection::generic_message`].
    fn generic_message(&self, msg: &GenericMessage) -> Result<GenericReply> {
        let msg = msg.clone();
        self.with_connection(move |conn| conn.generic_message(&msg))
    }

    /// Sends a connected CIP message (without sequence count) with the next sequence count and returns the
    /// raw reply frame. Does not open the CIP connection.
    fn send_connected_raw(&self, message: &[u8]) -> Result<Vec<u8>> {
        let message = message.to_vec();
        self.with_connection(move |conn| {
            let sequence = conn.next_sequence();
            conn.send_connected(sequence, &message)
        })
    }

    /// Sends an unconnected CIP message and returns the raw reply frame.
    fn send_unconnected_raw(&self, message: &[u8]) -> Result<Vec<u8>> {
        let message = message.to_vec();
        self.with_connection(move |conn| conn.send_unconnected(&message))
    }

    /// The identity of the module in `slot` of the rack at the end of the connection path.
    fn get_module_info(&self, slot: i64) -> Result<ModuleIdentity> {
        self.with_connection(move |conn| conn.get_module_info(slot))
    }

    /// The identity of the device at `route` (see [`crate::browse`]).
    fn identity_at(&self, route: &str) -> Result<ModuleIdentity> {
        let route = route.to_owned();
        self.with_connection(move |conn| conn.identity_at(&route))
    }

    /// What the ciplink device at `route` runs, None for any other device (see [`AppInfo`]).
    fn app_at(&self, route: &str) -> Result<Option<AppInfo>> {
        let route = route.to_owned();
        self.with_connection(move |conn| conn.app_at(&route))
    }

    /// The ports of the device at `route` (see [`crate::browse`]).
    fn ports_at(&self, route: &str) -> Result<Vec<PortInfo>> {
        let route = route.to_owned();
        self.with_connection(move |conn| conn.ports_at(&route))
    }

    /// Probes the slots, nodes or IP addresses on `port` of the device at `route` (`nodes`, by default the
    /// port's own) from `workers` connections at once; the nodes in address order (see [`crate::browse`]).
    fn browse_port(
        &self,
        route: &str,
        port: u16,
        nodes: Option<&[String]>,
        workers: usize,
    ) -> Result<Vec<Node>> {
        Ok(scan(self, route, port, nodes)?.collect(workers))
    }

    /// [`browse_port`](Self::browse_port), calling `found` with each node as it answers (in any order) until it
    /// returns false.
    fn scan_port(
        &self,
        route: &str,
        port: u16,
        nodes: Option<&[String]>,
        workers: usize,
        found: &mut dyn FnMut(Node) -> bool,
    ) -> Result<()> {
        scan(self, route, port, nodes)?.run(workers, found);
        Ok(())
    }
}

/// The probes of `port`, built in the driver's order of requests; they run on connections of their own.
fn scan<D: Cip + ?Sized>(
    driver: &D,
    route: &str,
    port: u16,
    nodes: Option<&[String]>,
) -> Result<Scan> {
    let route = route.to_owned();
    let nodes = nodes.map(<[String]>::to_vec);
    driver.with_connection(move |conn| conn.scan(&route, port, nodes.as_deref()))
}
