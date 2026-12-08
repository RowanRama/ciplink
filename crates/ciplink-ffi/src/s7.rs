//! The classic S7 driver (S7-300 / S7-400, S7-1200 / S7-1500 with PUT/GET): its constructor and its one extra
//! call. Its CPU identity is the JSON of [`ciplink_get_plc_info`] and [`ciplink_info`].

use super::*;
use ciplink_core::s7::S7Options;

pub(crate) const S7_KEYS: &[&str] = &[
    "socket_timeout",
    "rack",
    "slot",
    "connection_type",
    "local_tsap",
    "remote_tsap",
    "pdu_size",
    "max_items",
];

/// Creates a classic S7comm driver (ISO-on-TCP) for a Siemens S7-300 / S7-400, or an S7-1200 / S7-1500 with
/// PUT/GET access enabled, at `path` (`host` or `host:port`, default port 102). Not connected until
/// [`ciplink_open`]; a CPU refusing the COTP connection (a wrong rack or slot) is a [`CiplinkStatus::Comm`] error
/// there.
///
/// `options_json` may be NULL or `{}`; keys (all optional): `socket_timeout` (seconds, default 5), `rack` (0),
/// `slot` (1; 2 on an S7-300), `connection_type` (1 PG, 2 OP, 3 S7 basic; default 1), `local_tsap` (0x0100 =
/// 256), `remote_tsap` (instead of the one made of connection type, rack and slot; default null), `pdu_size`
/// (asked for in setup communication, 64 to 65535, default 960), `max_items` (most items per request, default 20), and
/// `reconnect`, `reconnect_min`, `reconnect_max`, `keep_alive` (default 30), `max_queue`, `request_deadline`,
/// `hex_dump` as [`ciplink_logix_new`].
///
/// Tag names are absolute addresses: `DB1.DBX0.0`, `DB1.DBW2:INT`, `DB1.DBD4:REAL{10}`, `MW10`, `I0.1`, `Q1.0`,
/// `DB2.DBB0:STRING[20]`, `T5`, `C3`. Besides the session calls (read, write, async, subscribe, connection
/// events, socket timeout) [`ciplink_get_plc_info`] and [`ciplink_info`] give the CPU identity `{"order_number",
/// "firmware", "module_type", "module_name", "station_name", "serial_number" (each str|null), "pdu_size": int}`;
/// the CIP-only and symbol calls return [`CiplinkStatus::Unsupported`].
///
/// # Safety
/// As [`ciplink_logix_new`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_s7_new(
    path: *const c_char,
    options_json: *const c_char,
    out: *mut *mut CiplinkDriver,
) -> CiplinkStatus {
    create(path, options_json, out, |path, o| {
        check_keys(o, "S7", &[S7_KEYS, SESSION_KEYS])?;
        let session = session::session_options(o)?;
        let options: S7Options = serde_json::from_value(Json::Object(o.clone()))
            .map_err(|e| FfiError::Invalid(format!("options: {e}")))?;
        if options.pdu_size < 64 {
            return Err(FfiError::Invalid(
                "option pdu_size must be 64 to 65535".into(),
            ));
        }
        Ok(Driver::S7(Box::new(S7Driver::with_session(
            path, options, session,
        )?)))
    })
}

/// The PDU size setup communication negotiated in `*out_size`, 0 before the first open. No I/O.
///
/// # Safety
/// `handle` is NULL or a live handle; `out_size` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_s7_pdu_size(
    handle: *const CiplinkDriver,
    out_size: *mut u16,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        if out_size.is_null() {
            return Err(FfiError::Invalid("output pointer is NULL".into()));
        }
        let Driver::S7(d) = &h.driver else {
            return Err(FfiError::Unsupported("s7_pdu_size"));
        };
        // SAFETY: not NULL and the caller passes a writable u16.
        unsafe { *out_size = d.pdu_size().unwrap_or(0) };
        Ok(())
    })
}

#[cfg(test)]
#[path = "s7_tests.rs"]
mod tests;
