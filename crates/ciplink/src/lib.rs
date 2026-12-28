//! EtherNet/IP (CIP) driver for Allen-Bradley Logix, Micro800 and SLC/MicroLogix PLCs.
//!
//! The Rust core of the ciplink package (a pycomm3 fork). The same driver is bound to Python, C/C++ and C#.
#![warn(missing_docs)]

pub mod adapter;
pub mod browse;
pub mod cip;
pub mod codes;
mod cotp;
mod driver;
pub mod epath;
mod error;
pub mod identity;
mod json;
pub mod logix;
pub mod modbus;
#[cfg(feature = "opcua")]
pub mod opcua;
pub mod packets;
#[doc(hidden)]
pub mod planner;
pub mod reader;
pub mod s7;
pub mod s7plus;
pub mod session;
pub mod slc;
pub mod status;
#[allow(missing_docs, unreachable_patterns)]
mod tables;
#[doc(hidden)]
pub mod tagpath;
pub mod transport;
pub mod types;
mod value;

pub use driver::{Cip, Driver};
pub use error::{CommKind, Error, ErrorKind, Result, TagError};
pub use value::Value;

/// The driver traits, for `use ciplink::prelude::*;`: [`Driver`] (open, read, write, subscribe, connection
/// state and stats of every driver on a session) and [`Cip`] (the CIP drivers' connection settings, generic
/// messages and browsing). Imported anonymously, so they never clash with a name of the caller's.
pub mod prelude {
    pub use crate::driver::{Cip as _, Driver as _};
}
