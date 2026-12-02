//! Per-connection diagnostics: the [`SessionStats`] snapshot, and the wire counters ([`Traffic`]) a protocol's link
//! layer bumps with relaxed atomics as frames go out and come back.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, SystemTime};

use super::ConnectionState;
use crate::{CommKind, Error};

/// A snapshot of a driver's connection diagnostics ([`Driver::stats`](crate::Driver::stats), on every driver with
/// a session). Taking it never waits for I/O.
///
/// Frame counters (`requests`, `replies`, `timeouts`, bytes, round trips, `crc_errors`, `bad_frames`) count what
/// went over the wire: one per request frame (a CIP encapsulation frame, a Modbus ADU, an S7comm-plus PDU), the
/// session's own frames (Register Session, Forward Open, keep-alive) included. Call counters (`errors`,
/// `rejected`) count the driver's requests as the session ran them: a read of several callers merged into one
/// counts once.
///
/// JSON: an object of these fields with `state_duration` named `state_seconds`; durations are seconds and
/// `last_error_time` seconds since the Unix epoch (floats or null).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct SessionStats {
    /// Where the link is now.
    pub state: ConnectionState,
    /// How long the link has been in `state`.
    #[serde(rename = "state_seconds", with = "crate::json::secs")]
    pub state_duration: Duration,
    /// Request frames sent.
    pub requests: u64,
    /// Reply frames received.
    pub replies: u64,
    /// Requests that failed as a whole (an error returned to the caller, a failed keep-alive or open); per-tag
    /// errors inside a reply do not count. Modbus: a request that failed on the wire (timeout, CRC, bad frame)
    /// comes back as per-tag errors, so it shows in `timeouts`, `crc_errors` and `bad_frames`, not here or in
    /// `last_error`.
    pub errors: u64,
    /// Request frames that got no reply within the socket timeout.
    pub timeouts: u64,
    /// Requests failed without being sent: queue full, past their deadline, made while reconnecting or closing, or made on the session thread.
    pub rejected: u64,
    /// Background reconnects that succeeded.
    pub reconnects: u64,
    /// The error that lost the link the last time, None if it was never lost.
    pub last_reconnect_cause: Option<String>,
    /// The last error a request failed with (see `errors`), None if none failed.
    pub last_error: Option<String>,
    /// When `last_error` happened.
    #[serde(serialize_with = "crate::json::opt_unix_secs")]
    pub last_error_time: Option<SystemTime>,
    /// Round trip of the last request frame (sent to reply received), None before the first reply.
    #[serde(serialize_with = "crate::json::opt_secs::serialize")]
    pub rtt_last: Option<Duration>,
    /// Mean round trip of the request frames.
    #[serde(serialize_with = "crate::json::opt_secs::serialize")]
    pub rtt_avg: Option<Duration>,
    /// Longest round trip of a request frame.
    #[serde(serialize_with = "crate::json::opt_secs::serialize")]
    pub rtt_max: Option<Duration>,
    /// Requests waiting in the queue now (subscription polls included), not counting the one in flight.
    pub queue_depth: usize,
    /// How long the oldest of them has waited, None with an empty queue.
    #[serde(serialize_with = "crate::json::opt_secs::serialize")]
    pub oldest_queued: Option<Duration>,
    /// Bytes of the request frames sent (S7comm-plus: the PDUs inside TLS).
    pub bytes_sent: u64,
    /// Bytes of the reply frames received.
    pub bytes_received: u64,
    /// Modbus RTU replies with a bad CRC (0 for other drivers).
    pub crc_errors: u64,
    /// Modbus replies that were malformed, short, from the wrong unit or not an answer to the request (0 for other
    /// drivers).
    pub bad_frames: u64,
}

/// The log target of the hex dump ([`SessionOptions::hex_dump`](super::SessionOptions::hex_dump)).
pub(crate) const DUMP_TARGET: &str = "ciplink::traffic";

/// The wire counters of one driver, shared by its session and its link layer. Every update is a few relaxed atomics, no locks.
#[derive(Debug, Default)]
pub(crate) struct Traffic {
    /// `host:port`, for the hex dump.
    endpoint: String,
    hex_dump: bool,
    requests: AtomicU64,
    replies: AtomicU64,
    timeouts: AtomicU64,
    bytes_sent: AtomicU64,
    bytes_received: AtomicU64,
    crc_errors: AtomicU64,
    bad_frames: AtomicU64,
    rtt_last: AtomicU64,
    rtt_total: AtomicU64,
    rtt_max: AtomicU64,
}

fn nanos(d: Duration) -> u64 {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}

/// `bytes` as lowercase hex pairs separated by spaces.
fn hex<'a>(bytes: impl IntoIterator<Item = &'a u8>) -> String {
    let mut out = String::new();
    for (i, b) in bytes.into_iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        let _ = write!(out, "{b:02x}");
    }
    out
}

impl Traffic {
    pub(crate) fn new(endpoint: String, hex_dump: bool) -> Self {
        Traffic {
            endpoint,
            hex_dump,
            ..Traffic::default()
        }
    }

    fn dump(&self, arrow: &str, parts: &[&[u8]]) {
        if self.hex_dump && log::log_enabled!(target: DUMP_TARGET, log::Level::Debug) {
            let bytes = hex(parts.iter().flat_map(|part| part.iter()));
            log::debug!(target: DUMP_TARGET, "{} {arrow} {bytes}", self.endpoint);
        }
    }

    /// A request frame went out.
    pub(crate) fn sent(&self, frame: &[u8]) {
        self.requests.fetch_add(1, Relaxed);
        self.bytes_sent.fetch_add(frame.len() as u64, Relaxed);
        self.dump(">>>", &[frame]);
    }

    /// A reply frame came back `rtt` after its request went out.
    pub(crate) fn received(&self, frame: &[u8], rtt: Duration) {
        self.received_parts(&[frame], rtt);
    }

    /// A reply frame read in parts (a header, then the rest) came back `rtt` after its request went out.
    pub(crate) fn received_parts(&self, parts: &[&[u8]], rtt: Duration) {
        let rtt = nanos(rtt);
        let len: usize = parts.iter().map(|part| part.len()).sum();
        self.replies.fetch_add(1, Relaxed);
        self.bytes_received.fetch_add(len as u64, Relaxed);
        self.rtt_last.store(rtt, Relaxed);
        self.rtt_total.fetch_add(rtt, Relaxed);
        self.rtt_max.fetch_max(rtt, Relaxed);
        self.dump("<<<", parts);
    }

    /// A request went out through a library that does not show its frames (OPC UA): counted, no bytes.
    #[cfg_attr(not(feature = "opcua"), allow(dead_code))]
    pub(crate) fn request(&self) {
        self.requests.fetch_add(1, Relaxed);
    }

    /// The reply to a [`request`](Self::request) came back `rtt` after it went out.
    #[cfg_attr(not(feature = "opcua"), allow(dead_code))]
    pub(crate) fn reply(&self, rtt: Duration) {
        let rtt = nanos(rtt);
        self.replies.fetch_add(1, Relaxed);
        self.rtt_last.store(rtt, Relaxed);
        self.rtt_total.fetch_add(rtt, Relaxed);
        self.rtt_max.fetch_max(rtt, Relaxed);
    }

    /// A request frame got no reply in time.
    pub(crate) fn timeout(&self) {
        self.timeouts.fetch_add(1, Relaxed);
    }

    /// A receive failed with `error`: counted as a timeout if it is one.
    pub(crate) fn receive_failed(&self, error: &Error) {
        if error.comm_kind() == Some(CommKind::Timeout) {
            self.timeout();
        }
    }

    /// A reply with a bad CRC (Modbus RTU).
    pub(crate) fn crc_error(&self) {
        self.crc_errors.fetch_add(1, Relaxed);
    }

    /// A malformed, short or unexpected reply (Modbus).
    pub(crate) fn bad_frame(&self) {
        self.bad_frames.fetch_add(1, Relaxed);
    }

    /// A whole reply frame that does not answer the request (Modbus TCP: another transaction id): a bad frame,
    /// not a reply.
    pub(crate) fn stray_reply(&self, parts: &[&[u8]]) {
        self.bad_frame();
        self.dump("<<<", parts);
    }

    pub(crate) fn reset(&self) {
        for counter in [
            &self.requests,
            &self.replies,
            &self.timeouts,
            &self.bytes_sent,
            &self.bytes_received,
            &self.crc_errors,
            &self.bad_frames,
            &self.rtt_last,
            &self.rtt_total,
            &self.rtt_max,
        ] {
            counter.store(0, Relaxed);
        }
    }

    /// Fills the wire fields of `stats`.
    pub(crate) fn fill(&self, stats: &mut SessionStats) {
        stats.requests = self.requests.load(Relaxed);
        stats.replies = self.replies.load(Relaxed);
        stats.timeouts = self.timeouts.load(Relaxed);
        stats.bytes_sent = self.bytes_sent.load(Relaxed);
        stats.bytes_received = self.bytes_received.load(Relaxed);
        stats.crc_errors = self.crc_errors.load(Relaxed);
        stats.bad_frames = self.bad_frames.load(Relaxed);
        if let Some(avg) = self.rtt_total.load(Relaxed).checked_div(stats.replies) {
            stats.rtt_last = Some(Duration::from_nanos(self.rtt_last.load(Relaxed)));
            stats.rtt_avg = Some(Duration::from_nanos(avg));
            stats.rtt_max = Some(Duration::from_nanos(self.rtt_max.load(Relaxed)));
        }
    }
}

/// The call counters, kept in the session's queue (updated under the queue lock the session thread already takes
/// after every unit of work).
#[derive(Debug, Default)]
pub(crate) struct Calls {
    pub(crate) errors: u64,
    pub(crate) rejected: u64,
    pub(crate) reconnects: u64,
    pub(crate) last_reconnect_cause: Option<String>,
    pub(crate) last_error: Option<(String, SystemTime)>,
}

impl Calls {
    pub(crate) fn failed(&mut self, error: &Error) {
        self.errors += 1;
        self.last_error = Some((error.to_string(), SystemTime::now()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CommKind;

    #[test]
    fn hex_is_spaced_lowercase_pairs() {
        assert_eq!(hex(&[]), "");
        assert_eq!(hex(&[0x6f, 0x00, 0xab]), "6f 00 ab");
        assert_eq!(hex([1u8, 2].iter().chain(&[3])), "01 02 03");
    }

    #[test]
    fn round_trips_are_last_mean_and_max() {
        let t = Traffic::default();
        t.sent(&[1, 2, 3]);
        t.received(&[1], Duration::from_millis(4));
        t.sent(&[1]);
        t.received(&[1, 2], Duration::from_millis(2));
        t.receive_failed(&Error::comm(CommKind::Timeout, "socket timed out"));
        t.receive_failed(&Error::comm(CommKind::Lost, "socket connection broken"));
        t.receive_failed(&Error::comm(CommKind::Lost, "lost: the peer timed out")); // only the kind counts
        let mut s = SessionStats::default();
        t.fill(&mut s);
        assert_eq!((s.requests, s.replies, s.timeouts), (2, 2, 1));
        assert_eq!((s.bytes_sent, s.bytes_received), (4, 3));
        assert_eq!(s.rtt_last, Some(Duration::from_millis(2)));
        assert_eq!(s.rtt_avg, Some(Duration::from_millis(3)));
        assert_eq!(s.rtt_max, Some(Duration::from_millis(4)));
        t.reset();
        let mut s = SessionStats::default();
        t.fill(&mut s);
        assert_eq!((s.requests, s.rtt_avg), (0, None));
    }
}
