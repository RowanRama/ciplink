//! Moving encapsulation frames: the TCP transport and the trait a test fake implements.

use crate::CommKind;
use crate::{Error, Result};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

/// Encapsulation header size; its bytes 2..4 hold the length of the data that follows.
pub const HEADER_SIZE: usize = 24;
/// Idle time before the first TCP keep-alive probe.
const KEEP_ALIVE_TIME: Duration = Duration::from_secs(10);
/// Time between TCP keep-alive probes.
const KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(5);

/// Sends request frames and receives reply frames, one encapsulation frame at a time.
///
/// The driver owns one transport per connection and never uses it from two threads at once.
pub trait Transport: Send {
    /// Sends one whole request frame.
    fn send(&mut self, frame: &[u8]) -> Result<()>;
    /// Receives one whole reply frame (header and data).
    fn receive(&mut self) -> Result<Vec<u8>>;
    /// Sets the timeout of later sends and receives, None to block forever. A receive has the timeout for the
    /// whole frame, however many pieces it arrives in.
    fn set_timeout(&mut self, timeout: Option<Duration>) -> Result<()>;
}

/// Opens a transport to `host:port`; the driver calls it on every `open()`.
pub type Connector =
    Box<dyn Fn(&str, u16, Option<Duration>) -> Result<Box<dyn Transport>> + Send + Sync>;

/// The default connector: a TCP connection with keep-alive.
pub fn tcp_connector() -> Connector {
    Box::new(|host, port, timeout| {
        Ok(Box::new(TcpTransport::connect(host, port, timeout)?) as Box<dyn Transport>)
    })
}

/// EtherNet/IP over TCP, keeping bytes received past a frame for the next one.
pub struct TcpTransport {
    stream: DeadlineStream,
    buffer: Vec<u8>,
}

impl TcpTransport {
    /// Connects to `host:port` within `timeout`.
    pub fn connect(host: &str, port: u16, timeout: Option<Duration>) -> Result<Self> {
        let stream = DeadlineStream::new(tcp_stream(host, port, timeout)?);
        let mut transport = TcpTransport {
            stream,
            buffer: Vec::with_capacity(4096),
        };
        transport.set_timeout(timeout)?;
        Ok(transport)
    }
}

/// A TCP connection to `host:port` (IPv4) within `timeout`, with no delay and TCP keep-alive. A failure is a
/// CommError `Failed to open socket to host:port: <the OS error>`.
pub(crate) fn tcp_stream(host: &str, port: u16, timeout: Option<Duration>) -> Result<TcpStream> {
    let fail = |kind, e: &dyn std::fmt::Display| {
        Error::comm(kind, format!("Failed to open socket to {host}:{port}: {e}"))
    };
    let addr = (host, port)
        .to_socket_addrs()
        .map_err(|e| fail(CommKind::Dns, &e))?
        .find(|a| a.is_ipv4())
        .ok_or_else(|| fail(CommKind::Dns, &"no IPv4 address"))?;
    let stream = match timeout {
        Some(t) => TcpStream::connect_timeout(&addr, t),
        None => TcpStream::connect(addr),
    }
    .map_err(|e| fail(CommKind::of_connect(&e), &e))?;
    stream
        .set_nodelay(true)
        .map_err(|e| fail(CommKind::Connect, &e))?;
    // finds a dead peer while idle (about a minute with the OS's probe count); not a reason to fail
    let keepalive = socket2::TcpKeepalive::new()
        .with_time(KEEP_ALIVE_TIME)
        .with_interval(KEEP_ALIVE_INTERVAL);
    if let Err(err) = socket2::SockRef::from(&stream).set_tcp_keepalive(&keepalive) {
        log::debug!("TCP keep-alive not set: {err}");
    }
    Ok(stream)
}

impl Transport for TcpTransport {
    fn send(&mut self, frame: &[u8]) -> Result<()> {
        self.stream
            .write_all(frame)
            .map_err(|_| Error::comm(CommKind::Lost, "socket connection broken."))
    }

    fn receive(&mut self) -> Result<Vec<u8>> {
        let mut chunk = [0u8; 4096];
        self.stream.start_reply();
        loop {
            if self.buffer.len() >= HEADER_SIZE {
                let size =
                    HEADER_SIZE + usize::from(u16::from_le_bytes([self.buffer[2], self.buffer[3]]));
                if self.buffer.len() >= size {
                    let rest = self.buffer.split_off(size);
                    return Ok(std::mem::replace(&mut self.buffer, rest));
                }
            }
            match self.stream.read(&mut chunk) {
                Ok(0) => {
                    return Err(Error::comm(
                        CommKind::Lost,
                        "socket connection closed before a complete frame was received",
                    ));
                }
                Ok(n) => self.buffer.extend_from_slice(&chunk[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                    ) =>
                {
                    return Err(Error::comm(CommKind::Timeout, "socket timed out"));
                }
                Err(e) => {
                    let kind = match CommKind::of_io(&e) {
                        CommKind::Other => CommKind::Lost,
                        kind => kind,
                    };
                    return Err(Error::comm(kind, "socket connection broken"));
                }
            }
        }
    }

    fn set_timeout(&mut self, timeout: Option<Duration>) -> Result<()> {
        self.stream
            .set_timeout(timeout)
            .map_err(|_| Error::comm(CommKind::Lost, "socket connection broken"))
    }
}

/// A TCP stream whose reads share one deadline per reply: a reply has the timeout in all, however many reads it
/// takes, as a Modbus reply has. The deadline starts at the first read after a write (or after
/// [`start_reply`](Self::start_reply)); each read waits only for what is left of it. None blocks forever, as does a
/// timeout too large to add to the current time.
pub(crate) struct DeadlineStream {
    stream: TcpStream,
    timeout: Option<Duration>,
    /// When the reply being read must be in; None until its first read.
    deadline: Option<Instant>,
}

impl DeadlineStream {
    /// Wraps `stream` with no timeout; [`set_timeout`](Self::set_timeout) sets it.
    pub(crate) fn new(stream: TcpStream) -> Self {
        DeadlineStream {
            stream,
            timeout: None,
            deadline: None,
        }
    }

    /// Sets the timeout of each reply and of each write.
    pub(crate) fn set_timeout(&mut self, timeout: Option<Duration>) -> std::io::Result<()> {
        self.stream.set_read_timeout(timeout)?;
        self.stream.set_write_timeout(timeout)?;
        self.timeout = timeout;
        self.deadline = None;
        Ok(())
    }

    /// The next read starts a new reply.
    pub(crate) fn start_reply(&mut self) {
        self.deadline = None;
    }
}

impl Read for DeadlineStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let now = Instant::now();
        // a timeout too large to add to now has no deadline: the socket's own read timeout applies
        let deadline = self
            .deadline
            .or_else(|| self.timeout.and_then(|t| now.checked_add(t)));
        if let Some(deadline) = deadline {
            self.deadline = Some(deadline);
            let left = deadline.saturating_duration_since(now);
            if left.is_zero() {
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            self.stream.set_read_timeout(Some(left))?;
        }
        self.stream.read(buf)
    }
}

impl Write for DeadlineStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.deadline = None;
        self.stream.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.stream.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn frame(len: u16, fill: u8) -> Vec<u8> {
        let mut f = vec![0u8; HEADER_SIZE + usize::from(len)];
        f[2..4].copy_from_slice(&len.to_le_bytes());
        f[HEADER_SIZE..].fill(fill);
        f
    }

    #[test]
    fn receive_splits_frames_that_arrive_together_and_in_pieces() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().expect("accept");
            let mut both = frame(3, 1);
            both.extend(frame(0, 0));
            s.write_all(&both).expect("write");
            let third = frame(5000, 7);
            s.write_all(&third[..10]).expect("write");
            std::thread::sleep(Duration::from_millis(20));
            s.write_all(&third[10..]).expect("write");
        });
        let mut t = TcpTransport::connect("127.0.0.1", port, Some(Duration::from_secs(5)))
            .expect("connect");
        assert_eq!(t.receive().expect("1"), frame(3, 1));
        assert_eq!(t.receive().expect("2"), frame(0, 0));
        assert_eq!(t.receive().expect("3"), frame(5000, 7));
        server.join().expect("join");
        assert!(matches!(t.receive(), Err(Error::Comm { .. })));
    }

    #[test]
    fn a_receive_past_the_timeout_says_it_timed_out() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let mut t = TcpTransport::connect("127.0.0.1", port, Some(Duration::from_millis(50)))
            .expect("connect");
        let _peer = listener.accept().expect("accept");
        assert_eq!(
            t.receive(),
            Err(Error::comm(CommKind::Timeout, "socket timed out"))
        );
    }

    #[test]
    fn a_frame_trickling_in_past_the_timeout_times_out() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let mut t = TcpTransport::connect("127.0.0.1", port, Some(Duration::from_millis(200)))
            .expect("connect");
        let (mut s, _) = listener.accept().expect("accept");
        // each piece well within the timeout of the one before, the whole frame far past it
        let server = std::thread::spawn(move || {
            for byte in frame(40, 1) {
                if s.write_all(&[byte]).is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        assert_eq!(
            t.receive(),
            Err(Error::comm(CommKind::Timeout, "socket timed out"))
        );
        drop(t);
        server.join().expect("join");
    }

    /// A connected pair: the client side wrapped with `timeout`, and the server side.
    fn deadline_pair(timeout: Option<Duration>) -> (DeadlineStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let client = TcpStream::connect(listener.local_addr().expect("addr")).expect("connect");
        let (server, _) = listener.accept().expect("accept");
        let mut stream = DeadlineStream::new(client);
        stream.set_timeout(timeout).expect("timeout");
        (stream, server)
    }

    #[test]
    fn a_write_starts_a_new_reply_deadline() {
        let (mut t, mut s) = deadline_pair(Some(Duration::from_millis(500)));
        let server = std::thread::spawn(move || {
            let mut request = [0u8; 1];
            for _ in 0..2 {
                s.read_exact(&mut request).expect("request");
                s.write_all(&[request[0]; 4]).expect("reply");
            }
            s.read_exact(&mut request).expect("request");
            // each byte well within the timeout of the one before, the whole reply far past it
            for _ in 0..30 {
                if s.write_all(&[3]).is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let mut reply = [0u8; 4];
        t.write_all(&[1]).expect("send 1");
        t.read_exact(&mut reply).expect("reply 1");
        assert_eq!(reply, [1; 4]);
        // the first reply's deadline, as if it had run out: the next write must clear it
        t.deadline = Some(Instant::now());
        t.write_all(&[2]).expect("send 2");
        assert_eq!(t.deadline, None);
        t.read_exact(&mut reply)
            .expect("reply 2 after a stale deadline");
        assert_eq!(reply, [2; 4]);
        t.write_all(&[3]).expect("send 3");
        let err = t.read_exact(&mut [0u8; 30]).expect_err("trickled reply");
        assert!(
            matches!(
                err.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ),
            "{err:?}"
        );
        drop(t);
        server.join().expect("join");
    }

    #[test]
    fn a_timeout_too_large_for_a_deadline_waits() {
        let (mut t, mut s) = deadline_pair(Some(Duration::MAX));
        s.write_all(&[7; 4]).expect("reply");
        let mut reply = [0u8; 4];
        t.read_exact(&mut reply).expect("reply");
        assert_eq!(reply, [7; 4]);
    }

    #[test]
    fn tcp_connections_have_keep_alive() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let t = TcpTransport::connect("127.0.0.1", port, Some(Duration::from_secs(5)))
            .expect("connect");
        let socket = socket2::SockRef::from(&t.stream.stream);
        assert!(socket.keepalive().expect("keepalive"));
    }
}
