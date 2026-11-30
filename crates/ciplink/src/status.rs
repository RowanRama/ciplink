//! CIP status text, error classification and lookup tables.

use crate::ErrorKind;
use crate::tables;

pub use crate::tables::{product_type, state, vendor};

/// The lookup tables, (key, text) sorted by key: the Python package builds `ciplink.cip.status_info` from them.
#[doc(hidden)]
pub use crate::tables::{
    ENCAP_STATUS, EXTEND_CODES, EXTERNAL_ACCESS, KEYSWITCH, PCCC_ERROR_CODE, PRODUCT_TYPES,
    SERVICE_STATUS, STATES, VENDORS,
};

/// Text of a CIP general status, e.g. `"Permission denied"`.
pub fn service_status_text(status: u8) -> String {
    tables::service_status(status)
        .map_or_else(|| format!("Unknown Error ({status:02x})"), str::to_owned)
}

/// Text of the extended status following the general status at `msg[start]`, None if there is none.
pub fn extended_status_text(msg: &[u8], start: usize) -> Option<String> {
    let status = *msg.get(start)?;
    if *msg.get(start + 1)? == 0 {
        return None;
    }
    let ext = extended_status_code(msg, start)?;
    let text = tables::extend_code(status, ext).unwrap_or("Extended status");
    Some(format!("{text}  ({status:02x}, {ext:02x})"))
}

/// The first extended status word after the general status at `msg[start]`, None if there is none.
pub fn extended_status_code(msg: &[u8], start: usize) -> Option<u16> {
    if *msg.get(start + 1)? == 0 {
        return None;
    }
    let bytes = msg.get(start + 2..start + 4)?;
    Some(u16::from_le_bytes([bytes[0], bytes[1]]))
}

/// The [`ErrorKind`] of a CIP general status and its first extended status word.
pub fn status_kind(status: u8, ext: Option<u16>) -> ErrorKind {
    use crate::codes::extended_status::{
        ADDRESS_OUT_OF_RANGE, BEYOND_END_OF_OBJECT, DATA_IN_USE, DIMENSIONS_CHANGED,
        INVALID_SYMBOL_NAME, NO_PASSWORD_ISSUED, PRIVILEGE_FAILURE, SYMBOL_DOES_NOT_EXIST,
        TYPE_MISMATCH, UPLOAD_DOWNLOAD_MODE, WRONG_DATA_TYPE,
    };
    use crate::codes::general_status::{
        DEVICE_STATE_CONFLICT, GENERAL_ERROR, INVALID_ATTRIBUTE_VALUE, INVALID_IOI,
        INVALID_PARAMETER, INVALID_VALUE, NOT_ENOUGH_DATA, OBJECT_DOES_NOT_EXIST,
        OBJECT_STATE_CONFLICT, PATH_DESTINATION_UNKNOWN, PATH_SEGMENT_ERROR, PRIVILEGE_VIOLATION,
        RESOURCE_UNAVAILABLE, SERVICE_NOT_SUPPORTED, TOO_MUCH_DATA,
    };
    if status == GENERAL_ERROR {
        return match ext {
            Some(ADDRESS_OUT_OF_RANGE | BEYOND_END_OF_OBJECT | SYMBOL_DOES_NOT_EXIST) => {
                ErrorKind::NotFound
            }
            Some(TYPE_MISMATCH | DIMENSIONS_CHANGED | WRONG_DATA_TYPE) => ErrorKind::BadValue,
            Some(PRIVILEGE_FAILURE..=NO_PASSWORD_ISSUED) => ErrorKind::Access,
            Some(UPLOAD_DOWNLOAD_MODE | DATA_IN_USE) => ErrorKind::Refused,
            Some(INVALID_SYMBOL_NAME) => ErrorKind::BadRequest,
            _ => ErrorKind::Device,
        };
    }
    match status {
        PATH_SEGMENT_ERROR | PATH_DESTINATION_UNKNOWN | OBJECT_DOES_NOT_EXIST => {
            ErrorKind::NotFound
        }
        PRIVILEGE_VIOLATION => ErrorKind::Access,
        OBJECT_STATE_CONFLICT | DEVICE_STATE_CONFLICT | RESOURCE_UNAVAILABLE => ErrorKind::Refused,
        INVALID_VALUE
        | INVALID_ATTRIBUTE_VALUE
        | NOT_ENOUGH_DATA
        | TOO_MUCH_DATA
        | INVALID_PARAMETER => ErrorKind::BadValue,
        SERVICE_NOT_SUPPORTED | INVALID_IOI => ErrorKind::BadRequest,
        _ => ErrorKind::Device,
    }
}

/// Text of an encapsulation status.
pub fn encap_status_text(status: u32) -> String {
    tables::encap_status(status).map_or_else(
        || format!("Unknown encapsulation status ({status:#06x})"),
        str::to_owned,
    )
}

/// Keyswitch position from the two Identity status bytes, `"UNKNOWN"` if not recognised.
pub fn keyswitch(a: u8, b: u8) -> &'static str {
    tables::keyswitch(a, b).unwrap_or("UNKNOWN")
}

/// External Access text of a symbol's access attribute, `"Unknown"` when absent (before v18) or unknown.
pub fn external_access(access: Option<u8>) -> &'static str {
    access
        .and_then(tables::external_access)
        .unwrap_or("Unknown")
}

/// Text of a PCCC status.
pub fn pccc_error_text(code: i32) -> Option<&'static str> {
    tables::pccc_error(code)
}
