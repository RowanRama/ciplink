//! The OPC UA client driver: its constructor and browse. Reads, writes, async calls, subscriptions, connection
//! events and stats are the generic session calls; the CIP-only calls and the socket timeout calls return
//! [`CiplinkStatus::Unsupported`].

use super::*;
use ciplink_core::opcua::{OpcUaDriver, OpcUaOptions};

pub(crate) const OPCUA_KEYS: &[&str] = &[
    "security_policy",
    "security_mode",
    "username",
    "password",
    "certificate_path",
    "private_key_path",
    "pki_dir",
    "trust_server_certs",
    "timeout",
];

/// Creates an OPC UA client for the endpoint `url` (`opc.tcp://host:port/path`, default port 4840). Not connected
/// until [`ciplink_open`]; a refused connection, certificate or identity is a [`CiplinkStatus::Comm`] error there.
///
/// `options_json` may be NULL or `{}`; keys (all optional): `security_policy` (`"None"`, `"Basic256Sha256"`,
/// `"Aes128_Sha256_RsaOaep"` or `"Aes256_Sha256_RsaPss"`, default `"None"`), `security_mode` (`"None"`, `"Sign"`
/// or `"SignAndEncrypt"`, default `"None"`), `username` and `password` (a username identity; anonymous without),
/// `certificate_path` and `private_key_path` (the client certificate, absolute or relative to `pki_dir`, both or
/// neither; default a self-signed one made on first use), `pki_dir` (default per user: `ciplink/opcua-pki` in
/// `%LOCALAPPDATA%` on Windows, else in `$XDG_DATA_HOME` or `~/.local/share`), `trust_server_certs` (development only:
/// accept any server certificate unchecked; default false: it must be in `pki_dir/trusted` and valid), `timeout` (seconds per request, 10), and `reconnect`, `reconnect_min`,
/// `reconnect_max`, `keep_alive`, `max_queue`, `request_deadline` as [`ciplink_logix_new`] (`hex_dump` is accepted
/// and has no effect: the library does not expose its frames). A malformed URL or option is a [`CiplinkStatus::Request`] or
/// [`CiplinkStatus::InvalidArgument`] error.
///
/// Tags are NodeId strings: `ns=2;s=Line1.Speed`, `i=2258`, `nsu=urn:example;s=Line1.Speed`. A result's `type` is
/// the OPC UA built-in type name (`"Double"`, `"Int32[3]"`).
///
/// # Safety
/// As [`ciplink_logix_new`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_opcua_new(
    url: *const c_char,
    options_json: *const c_char,
    out: *mut *mut CiplinkDriver,
) -> CiplinkStatus {
    create(url, options_json, out, |url, o| {
        check_keys(o, "OPC UA", &[OPCUA_KEYS, SESSION_KEYS])?;
        let options: OpcUaOptions = serde_json::from_value(Json::Object(o.clone()))
            .map_err(|e| FfiError::Invalid(format!("options: {e}")))?;
        Ok(Driver::OpcUa(Box::new(OpcUaDriver::with_session(
            url,
            options,
            session::session_options(o)?,
        )?)))
    })
}

/// The children of `node` (`"i=85"`, the Objects folder, to start) as a JSON array of
/// `{"node_id", "browse_name", "display_name", "node_class", "data_type"}` (`data_type` a variable's type name, else
/// null).
///
/// # Safety
/// `handle` is NULL or a live handle; `node` is a NUL-terminated string; `out_json` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ciplink_opcua_browse(
    handle: *const CiplinkDriver,
    node: *const c_char,
    out_json: *mut *mut c_char,
) -> CiplinkStatus {
    with_handle(handle, |h| {
        check_out(out_json)?;
        let node = arg_str(node, "node")?;
        let Driver::OpcUa(d) = &h.driver else {
            return Err(FfiError::Unsupported("opcua_browse"));
        };
        put_string(out_json, to_json(&d.browse(node)?))
    })
}

#[cfg(test)]
#[path = "opcua_tests.rs"]
mod tests;
