//! A PLC's connection state, a value's quality and an error's kind: enums inside the server, their lowercase
//! names on the wire.

use std::fmt;

use serde::{Serialize, Serializer};

macro_rules! named {
    ($t:ty) => {
        impl fmt::Display for $t {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl Serialize for $t {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.as_str())
            }
        }
    };
}

/// A PLC worker's connection state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlcState {
    /// Opening the connection (also between retries after one was lost).
    Connecting,
    /// Connected and polling.
    Connected,
    /// The connection was lost or could not be opened; retried after a backoff.
    Disconnected,
    /// The worker stopped (the server is stopping).
    Stopped,
}

impl PlcState {
    /// `connecting`, `connected`, `disconnected` or `stopped`.
    pub fn as_str(self) -> &'static str {
        match self {
            PlcState::Connecting => "connecting",
            PlcState::Connected => "connected",
            PlcState::Disconnected => "disconnected",
            PlcState::Stopped => "stopped",
        }
    }
}

named!(PlcState);

/// The quality of a cached value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quality {
    /// Read fine.
    Good,
    /// No such tag, or not accessible.
    Missing,
    /// The read failed; the last good value is kept.
    Bad,
    /// The connection is down; the last value is kept.
    Stale,
}

impl Quality {
    /// `good`, `missing`, `bad` or `stale`.
    pub fn as_str(self) -> &'static str {
        match self {
            Quality::Good => "good",
            Quality::Missing => "missing",
            Quality::Bad => "bad",
            Quality::Stale => "stale",
        }
    }

    /// The quality of a read that failed with this error kind (None: it did not fail).
    pub fn of(kind: Option<ciplink::ErrorKind>) -> Self {
        match kind {
            None => Quality::Good,
            Some(ciplink::ErrorKind::NotFound | ciplink::ErrorKind::Access) => Quality::Missing,
            Some(_) => Quality::Bad,
        }
    }
}

named!(Quality);

/// Why a write failed: a kind of the driver, or one of the server's own checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteErrorKind {
    /// The driver's (or the controller's) error kind; `comm` for a lost connection, `refused` while not connected,
    /// `bad_request` for a bad name.
    Core(ciplink::ErrorKind),
    /// The token may not write the tag.
    NotAllowed,
    /// The tag settings do not make the tag writable.
    NotWritable,
    /// The value is outside the tag's min / max.
    OutOfRange,
    /// The client has too many writes queued.
    Busy,
}

impl WriteErrorKind {
    /// The kind's name: ciplink's names and `not_allowed`, `not_writable`, `out_of_range`, `busy`.
    pub fn as_str(self) -> &'static str {
        match self {
            WriteErrorKind::Core(kind) => kind.as_str(),
            WriteErrorKind::NotAllowed => "not_allowed",
            WriteErrorKind::NotWritable => "not_writable",
            WriteErrorKind::OutOfRange => "out_of_range",
            WriteErrorKind::Busy => "busy",
        }
    }

    /// A retry never fixes it (a momentary release failing any other way is written again).
    pub fn is_final(self) -> bool {
        use ciplink::ErrorKind as E;
        matches!(
            self,
            WriteErrorKind::NotAllowed
                | WriteErrorKind::NotWritable
                | WriteErrorKind::OutOfRange
                | WriteErrorKind::Core(E::BadRequest | E::NotFound | E::Access | E::BadValue)
        )
    }
}

impl From<ciplink::ErrorKind> for WriteErrorKind {
    fn from(kind: ciplink::ErrorKind) -> Self {
        WriteErrorKind::Core(kind)
    }
}

named!(WriteErrorKind);

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn wire_names() {
        assert_eq!(json!(PlcState::Disconnected), json!("disconnected"));
        assert_eq!(json!(Quality::Stale), json!("stale"));
        assert_eq!(json!(WriteErrorKind::OutOfRange), json!("out_of_range"));
        assert_eq!(
            json!(WriteErrorKind::from(ciplink::ErrorKind::TableChanged)),
            json!("table_changed")
        );
        assert!(WriteErrorKind::NotWritable.is_final() && !WriteErrorKind::Busy.is_final());
        assert!(!WriteErrorKind::Core(ciplink::ErrorKind::Refused).is_final());
    }
}
