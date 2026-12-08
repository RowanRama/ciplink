//! Classic S7comm (ISO-on-TCP, RFC 1006) for Siemens S7-300 / S7-400 CPUs, and S7-1200 / S7-1500 CPUs with
//! PUT/GET access enabled, on the [session](crate::session) core. Separate from [`s7plus`](crate::s7plus), the
//! symbolic S7comm-plus protocol of the S7-1200 / S7-1500.
//!
//! Tag names are absolute addresses:
//!
//! ```text
//! address  = ["%"] location [":" type] ["{" count "}"]
//! location = "DB" n ".DB" ("X" byte "." bit | "B" byte | "W" byte | "D" byte)
//!          | ("I" | "E" | "Q" | "A" | "M") (["X"] byte "." bit | "B" byte | "W" byte | "D" byte)
//!          | "T" n | ("C" | "Z") n
//! ```
//!
//! The width letter picks the default type (X BOOL, B BYTE, W WORD, D DWORD) and the start byte; a `:TYPE`
//! suffix gives another type, whose size then decides how many bytes are read (`DB1.DBB0:STRING[20]`,
//! `DB1.DBD8:LREAL`). `{count}` reads a list of consecutive values (BOOLs: consecutive bits), `{1}` a list of
//! one. Examples: `DB1.DBX0.0`, `DB1.DBW2:INT`, `DB1.DBD4:REAL{10}`, `MW10`, `I0.1`, `Q1.0`, `MB20:STRING[8]`,
//! `T5`, `C3`.
//!
//! Types: BOOL, BYTE, WORD, DWORD, LWORD, SINT, USINT, INT, UINT, DINT, UDINT, LINT, ULINT, REAL, LREAL, CHAR,
//! WCHAR, STRING[n], WSTRING[n], DATE, TIME, TIME_OF_DAY (TOD), S5TIME, DATE_AND_TIME (DT), DTL. Values map as
//! for S7comm-plus: BYTE / WORD / DWORD / LWORD unsigned, TIME, S5TIME and timers milliseconds, counters
//! integers, dates and times ISO 8601 strings.

mod address;
mod driver;
mod pdu;
mod plan;
mod value;

pub use address::{Address, Area, S7Type};
pub use driver::{CpuInfo, DEFAULT_PORT, S7Driver, S7Options};

/// The codec, for the fuzz target and the tests. Not a stable API.
#[doc(hidden)]
pub mod wire {
    pub use super::pdu::*;
    pub use super::plan::*;
    pub use super::value::encode;

    /// [`decode`](super::value::decode) with an invalid value (a DTL of month 13) as its raw bytes.
    pub fn decode(address: &super::Address, bytes: &[u8]) -> crate::Value {
        super::value::decode(address, bytes).unwrap_or_else(|_| crate::Value::Bytes(bytes.to_vec()))
    }
}
