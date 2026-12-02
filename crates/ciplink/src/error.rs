use serde::ser::SerializeMap;
use serde::{Deserialize, Serialize, Serializer};
use std::fmt;

/// Result alias for ciplink operations.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What kind of failure a [`TagError`] is. JSON: its [`as_str`](Self::as_str) name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// No such tag, member, element or bit.
    NotFound,
    /// The write value does not fit the type (rejected locally or by the controller).
    BadValue,
    /// Malformed request: syntax, element count, bit on a REAL, path size.
    BadRequest,
    /// Exists but is not accessible: privilege, AOI local tag, keyswitch or password.
    Access,
    /// Nothing was done and it may work later: reload backoff, state conflict, busy.
    Refused,
    /// The tag table changed during the request, the result was discarded.
    TableChanged,
    /// The request or reply was lost or could not be parsed.
    Comm,
    /// Any other controller status.
    Device,
    /// An error that was not classified.
    Other,
}

impl ErrorKind {
    /// The lowercase name used by the Python package (`ErrorKind.value`).
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorKind::NotFound => "not_found",
            ErrorKind::BadValue => "bad_value",
            ErrorKind::BadRequest => "bad_request",
            ErrorKind::Access => "access",
            ErrorKind::Refused => "refused",
            ErrorKind::TableChanged => "table_changed",
            ErrorKind::Comm => "comm",
            ErrorKind::Device => "device",
            ErrorKind::Other => "other",
        }
    }
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What kind of communication failure a [`Error::Comm`] (or a per-tag error of kind [`ErrorKind::Comm`]) is.
/// JSON: its [`as_str`](Self::as_str) name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommKind {
    /// The connection could not be opened (host unreachable, serial port missing, connection setup failed).
    Connect,
    /// The target refused the connection or the session (TCP connection refused, session setup refused).
    Refused,
    /// The host name did not resolve to an IPv4 address.
    Dns,
    /// No reply in time.
    Timeout,
    /// The link was broken or closed by the peer.
    Lost,
    /// There is no connection: never opened, or the CIP session is gone.
    NotConnected,
    /// The link is down and reconnecting in the background.
    Reconnecting,
    /// The driver was closed (or dropped) before the request ran.
    Closed,
    /// TLS setup, handshake or certificate fingerprint failure.
    Tls,
    /// A malformed, truncated or unexpected frame.
    Protocol,
    /// The request queue was full.
    QueueFull,
    /// The request waited longer than its deadline in the queue.
    Deadline,
    /// The request was cancelled while it waited in the queue ([`Handle::cancel`](crate::session::Handle::cancel)).
    Cancelled,
    /// A failure inside the library: a panic, a thread that could not start, no random numbers.
    Internal,
    /// Not classified.
    Other,
}

impl CommKind {
    /// The lowercase name used in JSON and by the bindings, e.g. `"timeout"`, `"queue_full"`.
    pub fn as_str(self) -> &'static str {
        match self {
            CommKind::Connect => "connect",
            CommKind::Refused => "refused",
            CommKind::Dns => "dns",
            CommKind::Timeout => "timeout",
            CommKind::Lost => "lost",
            CommKind::NotConnected => "not_connected",
            CommKind::Reconnecting => "reconnecting",
            CommKind::Closed => "closed",
            CommKind::Tls => "tls",
            CommKind::Protocol => "protocol",
            CommKind::QueueFull => "queue_full",
            CommKind::Deadline => "deadline",
            CommKind::Cancelled => "cancelled",
            CommKind::Internal => "internal",
            CommKind::Other => "other",
        }
    }

    /// The kind of an I/O error on an open link: a timeout, a broken link, else `Other`.
    pub fn of_io(err: &std::io::Error) -> Self {
        use std::io::ErrorKind as Io;
        match err.kind() {
            Io::TimedOut | Io::WouldBlock => CommKind::Timeout,
            Io::ConnectionReset
            | Io::ConnectionAborted
            | Io::BrokenPipe
            | Io::UnexpectedEof
            | Io::NotConnected => CommKind::Lost,
            Io::ConnectionRefused => CommKind::Refused,
            _ => CommKind::Other,
        }
    }

    /// The kind of an I/O error opening a link: refused, timed out, else `Connect`.
    pub fn of_connect(err: &std::io::Error) -> Self {
        match err.kind() {
            std::io::ErrorKind::ConnectionRefused => CommKind::Refused,
            std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => CommKind::Timeout,
            _ => CommKind::Connect,
        }
    }
}

impl fmt::Display for CommKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A per-tag error: its message, kind, and the CIP general status and first extended status word of a
/// controller error. JSON: `{"message", "kind", "status", "ext", "comm"}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagError {
    /// Human readable message.
    pub message: String,
    /// Classification of the failure.
    pub kind: ErrorKind,
    /// CIP general status of a controller error.
    pub status: Option<u8>,
    /// First extended status word of a controller error.
    pub ext: Option<u16>,
    /// The kind of a communication failure ([`ErrorKind::Comm`]), when it is known.
    pub comm: Option<CommKind>,
}

impl TagError {
    /// A TagError without a controller status.
    pub fn new(message: impl Into<String>, kind: ErrorKind) -> Self {
        TagError {
            message: message.into(),
            kind,
            status: None,
            ext: None,
            comm: None,
        }
    }

    /// A communication failure of kind `comm` ([`ErrorKind::Comm`]).
    pub fn comm(comm: CommKind, message: impl Into<String>) -> Self {
        TagError {
            comm: Some(comm),
            ..TagError::new(message, ErrorKind::Comm)
        }
    }
}

impl fmt::Display for TagError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// Errors raised by ciplink, one variant per exception class of the Python package.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum Error {
    /// Connection related failure (`CommError`).
    #[error("{message}")]
    Comm {
        /// What kind of communication failure it is.
        kind: CommKind,
        /// Message.
        message: String,
    },
    /// Binary encoding or decoding failed (`DataError`).
    #[error("{0}")]
    Data(String),
    /// Decoding found no data at all where a value should start (`BufferEmptyError`).
    #[error("")]
    BufferEmpty,
    /// A reply could not be used (`ResponseError`); `kind` is set when the cause is classified.
    #[error("{message}")]
    Response {
        /// Message.
        message: String,
        /// Classification carried with the error, if any.
        kind: Option<ErrorKind>,
        /// CIP general status, if a controller status caused it.
        status: Option<u8>,
        /// First extended status word, if any.
        ext: Option<u16>,
    },
    /// A request could not be built from the caller's input (`RequestError`).
    #[error("{message}")]
    Request {
        /// Message.
        message: String,
        /// Classification carried with the error, if any.
        kind: Option<ErrorKind>,
    },
}

impl Error {
    /// A `RequestError` without a classification.
    pub fn request(message: impl Into<String>) -> Self {
        Error::Request {
            message: message.into(),
            kind: None,
        }
    }

    /// A `RequestError` carrying an [`ErrorKind`].
    pub fn request_kind(message: impl Into<String>, kind: ErrorKind) -> Self {
        Error::Request {
            message: message.into(),
            kind: Some(kind),
        }
    }

    /// A `ResponseError` without a classification.
    pub fn response(message: impl Into<String>) -> Self {
        Error::Response {
            message: message.into(),
            kind: None,
            status: None,
            ext: None,
        }
    }

    /// A `ResponseError` carrying a [`TagError`]'s classification.
    pub fn response_tag(error: TagError) -> Self {
        Error::Response {
            message: error.message,
            kind: Some(error.kind),
            status: error.status,
            ext: error.ext,
        }
    }

    /// A `DataError`.
    pub fn data(message: impl Into<String>) -> Self {
        Error::Data(message.into())
    }

    /// A `CommError` of kind `kind`.
    pub fn comm(kind: CommKind, message: impl Into<String>) -> Self {
        Error::Comm {
            kind,
            message: message.into(),
        }
    }

    /// The message: the Display text, except `"buffer empty"` for [`Error::BufferEmpty`] (whose Display text is
    /// empty, as Python's `BufferEmptyError`).
    pub fn message(&self) -> String {
        match self {
            Error::BufferEmpty => "buffer empty".to_owned(),
            e => e.to_string(),
        }
    }

    /// The name of its Python exception class in snake case: `comm`, `data`, `buffer_empty`, `response`,
    /// `request`.
    pub fn type_name(&self) -> &'static str {
        match self {
            Error::Comm { .. } => "comm",
            Error::Data(_) => "data",
            Error::BufferEmpty => "buffer_empty",
            Error::Response { .. } => "response",
            Error::Request { .. } => "request",
        }
    }

    /// The kind of a `CommError`, None for any other error.
    pub fn comm_kind(&self) -> Option<CommKind> {
        match self {
            Error::Comm { kind, .. } => Some(*kind),
            _ => None,
        }
    }

    /// The classification this error carries, if any.
    pub fn carried_kind(&self) -> Option<ErrorKind> {
        match self {
            Error::Response { kind, .. } | Error::Request { kind, .. } => *kind,
            _ => None,
        }
    }

    /// The default kind of an error caught around a request: RequestError is a bad request, CommError a
    /// communication failure, anything else a device error.
    pub fn default_kind(&self) -> ErrorKind {
        match self {
            Error::Request { .. } => ErrorKind::BadRequest,
            Error::Comm { .. } => ErrorKind::Comm,
            _ => ErrorKind::Device,
        }
    }

    /// This error as a [`TagError`]: the kind (and status) it carries, else `kind`; its message unless
    /// `message` replaces it.
    pub fn to_tag_error(&self, kind: ErrorKind, message: Option<String>) -> TagError {
        let message = message.unwrap_or_else(|| self.to_string());
        match self {
            Error::Response {
                kind: Some(carried),
                status,
                ext,
                ..
            } => TagError {
                message,
                kind: *carried,
                status: *status,
                ext: *ext,
                comm: None,
            },
            Error::Request {
                kind: Some(carried),
                ..
            } => TagError::new(message, *carried),
            Error::Comm { kind: comm, .. } => TagError {
                comm: Some(*comm),
                ..TagError::new(message, kind)
            },
            _ => TagError::new(message, kind),
        }
    }
}

/// JSON: `{"type": "comm" | "data" | "buffer_empty" | "response" | "request", "message": str, "kind": ErrorKind or
/// null, "comm": CommKind or null, "status": int or null, "ext": int or null}`; `kind` is the carried kind (`comm`
/// for a CommError).
impl Serialize for Error {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let (status, ext) = match self {
            Error::Response { status, ext, .. } => (*status, *ext),
            _ => (None, None),
        };
        let kind = match self {
            Error::Comm { .. } => Some(ErrorKind::Comm),
            e => e.carried_kind(),
        };
        let mut map = s.serialize_map(Some(6))?;
        map.serialize_entry("type", self.type_name())?;
        map.serialize_entry("message", &self.message())?;
        map.serialize_entry("kind", &kind)?;
        map.serialize_entry("comm", &self.comm_kind())?;
        map.serialize_entry("status", &status)?;
        map.serialize_entry("ext", &ext)?;
        map.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_shapes() {
        let e = Error::comm(CommKind::QueueFull, "full");
        assert_eq!(
            serde_json::to_string(&e).unwrap_or_default(),
            r#"{"type":"comm","message":"full","kind":"comm","comm":"queue_full","status":null,"ext":null}"#
        );
        let t = TagError::comm(CommKind::Timeout, "late");
        assert_eq!(
            serde_json::to_string(&t).unwrap_or_default(),
            r#"{"message":"late","kind":"comm","status":null,"ext":null,"comm":"timeout"}"#
        );
        assert_eq!(
            serde_json::to_string(&Error::BufferEmpty).unwrap_or_default(),
            r#"{"type":"buffer_empty","message":"buffer empty","kind":null,"comm":null,"status":null,"ext":null}"#
        );
        for kind in [CommKind::NotConnected, CommKind::Lost, CommKind::Other] {
            let json = serde_json::to_value(kind).unwrap_or_default();
            assert_eq!(json, kind.as_str());
        }
        for kind in [
            ErrorKind::NotFound,
            ErrorKind::TableChanged,
            ErrorKind::Comm,
        ] {
            let json = serde_json::to_value(kind).unwrap_or_default();
            assert_eq!(json, kind.as_str());
        }
    }
}
