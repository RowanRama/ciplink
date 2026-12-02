//! serde helpers for the JSON shapes of the public types (see `docs/dev/json-shapes.md`): durations as seconds,
//! times as seconds since the Unix epoch, raw bytes as `{"$bytes": "<hex>"}`.

use serde::de::Error as _;
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serializer};
use std::fmt::Write as _;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Bytes as `{"$bytes": "<lowercase hex>"}`.
pub(crate) fn bytes<S: Serializer>(b: &[u8], s: S) -> Result<S::Ok, S::Error> {
    let mut hex = String::with_capacity(b.len() * 2);
    for byte in b {
        let _ = write!(hex, "{byte:02x}");
    }
    let mut map = s.serialize_map(Some(1))?;
    map.serialize_entry("$bytes", &hex)?;
    map.end()
}

/// The bytes of a hex string, None if it is not an even number of hex digits.
pub(crate) fn parse_hex(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| {
            hex.get(i..i + 2)
                .and_then(|b| u8::from_str_radix(b, 16).ok())
        })
        .collect()
}

fn duration<E: serde::de::Error>(secs: f64) -> Result<Duration, E> {
    Duration::try_from_secs_f64(secs)
        .map_err(|_| E::custom(format!("{secs} is not a duration in seconds")))
}

/// A duration as seconds (a float).
pub(crate) mod secs {
    use super::*;

    pub(crate) fn serialize<S: Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_f64(d.as_secs_f64())
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
        duration(f64::deserialize(d)?)
    }
}

/// An optional duration as seconds or null.
pub(crate) mod opt_secs {
    use super::*;

    pub(crate) fn serialize<S: Serializer>(d: &Option<Duration>, s: S) -> Result<S::Ok, S::Error> {
        match d {
            Some(d) => s.serialize_some(&d.as_secs_f64()),
            None => s.serialize_none(),
        }
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Option<Duration>, D::Error> {
        Option::<f64>::deserialize(d)?.map(duration).transpose()
    }
}

/// An optional time as seconds since the Unix epoch (a float) or null.
pub(crate) fn opt_unix_secs<S: Serializer>(
    t: &Option<SystemTime>,
    s: S,
) -> Result<S::Ok, S::Error> {
    match t.and_then(|t| t.duration_since(UNIX_EPOCH).ok()) {
        Some(d) => s.serialize_some(&d.as_secs_f64()),
        None => s.serialize_none(),
    }
}

/// A value whose JSON is its `as_str()` text and that parses back with `parse`.
pub(crate) fn text<'de, D: Deserializer<'de>, T>(
    d: D,
    parse: impl FnOnce(&str) -> Option<T>,
    what: &str,
) -> Result<T, D::Error> {
    let text = String::deserialize(d)?;
    parse(&text).ok_or_else(|| D::Error::custom(format!("{text:?} is not a {what}")))
}

#[cfg(test)]
mod tests {
    use crate::logix::driver::LogixOptions;
    use crate::modbus::{ModbusOptions, WordOrder};
    use crate::session::{ConnectionEvent, SessionOptions, SessionStats};
    use crate::{CommKind, Error};
    use serde_json::json;
    use std::time::Duration;

    #[test]
    fn options_are_flat_objects_in_seconds() {
        let o: LogixOptions =
            serde_json::from_value(json!({"socket_timeout": 2.5, "init_tags": false}))
                .unwrap_or_default();
        assert_eq!(o.cip.socket_timeout, Some(Duration::from_millis(2500)));
        assert!(!o.init_tags && o.init_program_tags);
        let back = serde_json::to_value(&o).unwrap_or_default();
        assert_eq!(back["socket_timeout"], 2.5);
        assert_eq!(back["connection_size"], 4000);
        assert!(back["tag_cache_file"].is_null());

        let s: SessionOptions =
            serde_json::from_value(json!({"keep_alive": null, "reconnect_min": 0.02}))
                .unwrap_or_default();
        assert_eq!(s.keep_alive, None);
        assert_eq!(s.reconnect_min, Duration::from_millis(20));
        assert!(serde_json::from_value::<SessionOptions>(json!({"reconnect_min": -1})).is_err());

        let m: ModbusOptions =
            serde_json::from_value(json!({"word_order": "cdab"})).unwrap_or_default();
        assert_eq!(m.word_order, WordOrder::Cdab);
        assert_eq!(
            serde_json::to_value(&m).unwrap_or_default()["word_order"],
            "CDAB"
        );
    }

    #[test]
    fn stats_and_events() {
        let stats = SessionStats {
            rtt_last: Some(Duration::from_millis(5)),
            ..SessionStats::default()
        };
        let j = serde_json::to_value(&stats).unwrap_or_default();
        assert_eq!(j["state"], "closed");
        assert_eq!(j["state_seconds"], 0.0);
        assert_eq!(j["rtt_last"], 0.005);
        assert!(j["last_error_time"].is_null());
        let e = ConnectionEvent::Reconnecting {
            attempt: 2,
            delay: Duration::from_millis(200),
            cause: Error::comm(CommKind::Refused, "no"),
        };
        assert_eq!(
            serde_json::to_string(&e).unwrap_or_default(),
            r#"{"event":"reconnecting","attempt":2,"delay":0.2,"error":"no","comm":"refused"}"#
        );
    }
}
