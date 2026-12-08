//! Diagnostics: the per-PLC fields of `/stats`, the Prometheus text of `/metrics` and the `/status` page.

use std::fmt::Write as _;
use std::sync::atomic::Ordering;

use ciplink::session::SessionStats;
use serde_json::{Map, Value as Json, json};

use crate::tagservice::Shared;
use crate::values::now_ms;
use crate::worker::{MAX_TAG_ERRORS, PlcWorker, Stats, round1};

/// The server's version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The content type of `/metrics`: the Prometheus text exposition format.
pub const METRICS_CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

const STATUS_PAGE: &str = include_str!("status.html");

/// A driver's [`SessionStats`] as JSON, with the keys of the bindings' `stats()` (seconds as floats).
pub fn session_json(s: &SessionStats) -> Json {
    serde_json::to_value(s).unwrap_or_default()
}

/// Seconds since the server started.
fn uptime(shared: &Shared) -> f64 {
    shared.started.elapsed().as_secs_f64()
}

/// `/stats`: the server's counters and each PLC's.
pub fn stats(shared: &Shared) -> Json {
    let plcs: Map<String, Json> = shared
        .workers
        .iter()
        .map(|(name, w)| (name.clone(), Json::Object(plc_json(shared, w))))
        .collect();
    json!({
        "version": VERSION,
        "now_ms": now_ms(),
        "uptime_s": round1(uptime(shared)),
        "sessions": shared.sessions.load(Ordering::Relaxed),
        "writes": shared.writes.load(Ordering::Relaxed),
        "write_rejects": shared.write_rejects.load(Ordering::Relaxed),
        "momentary_timeouts": shared.momentary_timeouts.load(Ordering::Relaxed),
        "audit_errors": shared.audit_errors.load(Ordering::Relaxed),
        "mqtt": mqtt_json(shared),
        "plcs": plcs,
    })
}

/// The MQTT publisher in `/stats`, null without `[mqtt]`.
fn mqtt_json(shared: &Shared) -> Json {
    if shared.config.mqtt.is_none() {
        return Json::Null;
    }
    let m = &shared.mqtt;
    json!({
        "connected": m.connected.load(Ordering::Relaxed),
        "connects": m.connects.load(Ordering::Relaxed),
        "disconnects": m.disconnects.load(Ordering::Relaxed),
        "publish_errors": m.publish_errors.load(Ordering::Relaxed),
        "last_error": m.last_error(),
    })
}

/// A PLC in `/stats`.
fn plc_json(shared: &Shared, worker: &PlcWorker) -> Map<String, Json> {
    let stats = worker.stats();
    let (missing, missing_count) = worker.missing();
    let tag_errors: Map<String, Json> = stats
        .tag_errors
        .iter()
        .map(|(tag, e)| (tag.clone(), json!({"count": e.count, "error": e.error})))
        .collect();
    let mut entry = Map::new();
    entry.insert("state".into(), json!(worker.state()));
    entry.insert("state_s".into(), json!(round1(worker.state_seconds())));
    entry.insert("reconnects".into(), json!(stats.reconnects));
    entry.insert("reloads".into(), json!(stats.reloads));
    entry.insert("last_error".into(), json!(stats.last_error));
    entry.insert("last_error_ts".into(), json!(stats.last_error_ts));
    entry.insert("cycles".into(), json!(stats.cycles));
    entry.insert("avg_cycle_ms".into(), json!(stats.avg_cycle_ms.map(round1)));
    entry.insert("max_cycle_ms".into(), json!(stats.max_cycle_ms.map(round1)));
    entry.insert("tags_polled".into(), json!(stats.tags_polled));
    entry.insert("read_errors".into(), json!(stats.read_errors));
    entry.insert("tag_errors".into(), Json::Object(tag_errors));
    entry.insert("writes_ok".into(), json!(stats.writes_ok));
    entry.insert("writes_failed".into(), json!(stats.writes_failed));
    entry.insert("missing".into(), json!(missing_count));
    entry.insert("missing_tags".into(), json!(missing));
    entry.insert(
        "session".into(),
        stats.session.as_ref().map_or(Json::Null, session_json),
    );
    entry.insert("reads_per_cycle".into(), json!(stats.reads_per_cycle));
    entry.insert("tags_per_cycle".into(), json!(stats.tags_per_cycle));
    entry.insert("last_cycle_ms".into(), json!(stats.last_cycle_ms));
    entry.insert("cycle_ms".into(), json!(shared.config.cycle_ms));
    entry.insert("overruns".into(), json!(stats.overruns));
    entry.insert("subscriptions".into(), json!(worker.subscriptions()));
    entry.extend(worker.tier_counts());
    entry.insert("group_fallbacks".into(), json!(stats.group_fallbacks));
    entry.insert("groups".into(), Json::Object(worker.group_stats()));
    entry
}

// ------------------------------------------------------------------------------------------------ /metrics

/// A label value with `\`, `"` and newlines escaped.
fn label(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

/// The text of one metric family: its HELP and TYPE, then a line per (labels, value).
fn family(out: &mut String, name: &str, kind: &str, help: &str, samples: &[(String, f64)]) {
    let _ = writeln!(out, "# HELP {name} {help}");
    let _ = writeln!(out, "# TYPE {name} {kind}");
    for (labels, value) in samples {
        if labels.is_empty() {
            let _ = writeln!(out, "{name} {value}");
        } else {
            let _ = writeln!(out, "{name}{{{labels}}} {value}");
        }
    }
}

/// `/metrics`: the server's and each PLC's counters in the Prometheus text format, labelled by PLC name.
pub fn metrics(shared: &Shared) -> String {
    let plcs: Vec<(String, &PlcWorker, Stats)> = shared
        .workers
        .iter()
        .map(|(name, w)| (format!("plc=\"{}\"", label(name)), w.as_ref(), w.stats()))
        .collect();
    let mut out = String::new();
    let one = |out: &mut String, name: &str, kind: &str, help: &str, value: f64| {
        family(out, name, kind, help, &[(String::new(), value)]);
    };
    family(
        &mut out,
        "ciplink_server_info",
        "gauge",
        "The server version (always 1).",
        &[(format!("version=\"{}\"", label(VERSION)), 1.0)],
    );
    one(
        &mut out,
        "ciplink_server_uptime_seconds",
        "gauge",
        "Seconds since the server started.",
        uptime(shared),
    );
    let count = |n: &std::sync::atomic::AtomicU64| n.load(Ordering::Relaxed) as f64;
    let clients = shared.sessions.load(Ordering::Relaxed) as f64;
    one(
        &mut out,
        "ciplink_server_clients",
        "gauge",
        "Clients of the tag service: WebSocket clients past hello, and the OPC UA server's and the MQTT publisher's own.",
        clients,
    );
    one(
        &mut out,
        "ciplink_server_writes_total",
        "counter",
        "Writes queued to a PLC, momentary included.",
        count(&shared.writes),
    );
    one(
        &mut out,
        "ciplink_server_write_rejects_total",
        "counter",
        "Writes rejected by the server's checks.",
        count(&shared.write_rejects),
    );
    one(
        &mut out,
        "ciplink_server_momentary_timeouts_total",
        "counter",
        "Momentary buttons released by their watchdog.",
        count(&shared.momentary_timeouts),
    );
    one(
        &mut out,
        "ciplink_server_audit_errors_total",
        "counter",
        "Audit log lines that could not be written.",
        count(&shared.audit_errors),
    );
    if shared.config.mqtt.is_some() {
        let m = &shared.mqtt;
        one(
            &mut out,
            "ciplink_mqtt_connected",
            "gauge",
            "1 while the MQTT publisher is connected to its broker, else 0.",
            f64::from(u8::from(m.connected.load(Ordering::Relaxed))),
        );
        one(
            &mut out,
            "ciplink_mqtt_connects_total",
            "counter",
            "Connections the MQTT publisher made to its broker.",
            count(&m.connects),
        );
        one(
            &mut out,
            "ciplink_mqtt_disconnects_total",
            "counter",
            "Broker connections the MQTT publisher lost.",
            count(&m.disconnects),
        );
        one(
            &mut out,
            "ciplink_mqtt_publish_errors_total",
            "counter",
            "MQTT messages not sent (the client's queue full).",
            count(&m.publish_errors),
        );
    }

    type Get = fn(&PlcWorker, &Stats) -> Option<f64>;
    let per_plc: [(&str, &str, &str, Get); 14] = [
        (
            "ciplink_plc_connected",
            "gauge",
            "1 while the PLC is connected, else 0.",
            |w, _| {
                Some(f64::from(u8::from(
                    w.state() == crate::kinds::PlcState::Connected,
                )))
            },
        ),
        (
            "ciplink_plc_state_seconds",
            "gauge",
            "Seconds since the PLC last connected or lost its connection.",
            |w, _| Some(w.state_seconds()),
        ),
        (
            "ciplink_plc_reconnects_total",
            "counter",
            "Reconnect attempts.",
            |_, s| Some(s.reconnects as f64),
        ),
        (
            "ciplink_plc_reloads_total",
            "counter",
            "Tag table reloads seen.",
            |_, s| Some(s.reloads as f64),
        ),
        (
            "ciplink_plc_poll_cycles_total",
            "counter",
            "Poll cycles run.",
            |_, s| Some(s.cycles as f64),
        ),
        (
            "ciplink_plc_cycle_last_seconds",
            "gauge",
            "Duration of the last poll cycle.",
            |_, s| s.last_cycle_ms.map(|ms| ms / 1000.0),
        ),
        (
            "ciplink_plc_cycle_avg_seconds",
            "gauge",
            "Mean duration of the poll cycles.",
            |_, s| s.avg_cycle_ms.map(|ms| ms / 1000.0),
        ),
        (
            "ciplink_plc_cycle_max_seconds",
            "gauge",
            "Longest poll cycle.",
            |_, s| s.max_cycle_ms.map(|ms| ms / 1000.0),
        ),
        (
            "ciplink_plc_cycle_overruns_total",
            "counter",
            "Poll cycles that took longer than their period.",
            |_, s| Some(s.overruns as f64),
        ),
        (
            "ciplink_plc_tags_polled_total",
            "counter",
            "Tags read by the poll cycles.",
            |_, s| Some(s.tags_polled as f64),
        ),
        (
            "ciplink_plc_subscriptions",
            "gauge",
            "Tags subscribed at any tier.",
            |w, _| Some(w.subscriptions() as f64),
        ),
        (
            "ciplink_plc_read_errors_total",
            "counter",
            "Tag reads that failed (missing tags not counted).",
            |_, s| Some(s.read_errors as f64),
        ),
        (
            "ciplink_plc_missing_tags",
            "gauge",
            "Subscribed tags the PLC does not have or will not let be read.",
            |w, _| Some(w.missing_count() as f64),
        ),
        (
            "ciplink_plc_group_fallbacks_total",
            "counter",
            "Whole struct reads that failed, read member by member.",
            |_, s| Some(s.group_fallbacks as f64),
        ),
    ];
    for (name, kind, help, get) in per_plc {
        let samples: Vec<(String, f64)> = plcs
            .iter()
            .filter_map(|(labels, w, s)| get(w, s).map(|v| (labels.clone(), v)))
            .collect();
        family(&mut out, name, kind, help, &samples);
    }
    let writes: Vec<(String, f64)> = plcs
        .iter()
        .flat_map(|(labels, _, s)| {
            [
                (format!("{labels},result=\"ok\""), s.writes_ok as f64),
                (
                    format!("{labels},result=\"failed\""),
                    s.writes_failed as f64,
                ),
            ]
        })
        .collect();
    family(
        &mut out,
        "ciplink_plc_writes_total",
        "counter",
        "Writes the PLC worker finished, by result.",
        &writes,
    );
    let tag_errors: Vec<(String, f64)> = plcs
        .iter()
        .flat_map(|(labels, _, s)| {
            s.tag_errors
                .iter()
                .map(move |(tag, e)| (format!("{labels},tag=\"{}\"", label(tag)), e.count as f64))
        })
        .collect();
    family(
        &mut out,
        "ciplink_plc_tag_read_errors_total",
        "counter",
        "Failed reads per tag (the first 50 tags that failed).",
        &tag_errors,
    );

    type GetSession = fn(&SessionStats) -> Option<f64>;
    let session: [(&str, &str, &str, GetSession); 13] = [
        (
            "ciplink_session_requests_total",
            "counter",
            "Request frames the driver sent (this connection).",
            |s| Some(s.requests as f64),
        ),
        (
            "ciplink_session_replies_total",
            "counter",
            "Reply frames the driver received.",
            |s| Some(s.replies as f64),
        ),
        (
            "ciplink_session_errors_total",
            "counter",
            "Driver requests that failed as a whole.",
            |s| Some(s.errors as f64),
        ),
        (
            "ciplink_session_timeouts_total",
            "counter",
            "Request frames without a reply in time.",
            |s| Some(s.timeouts as f64),
        ),
        (
            "ciplink_session_rejected_total",
            "counter",
            "Driver requests failed without being sent.",
            |s| Some(s.rejected as f64),
        ),
        (
            "ciplink_session_bytes_sent_total",
            "counter",
            "Bytes of the request frames.",
            |s| Some(s.bytes_sent as f64),
        ),
        (
            "ciplink_session_bytes_received_total",
            "counter",
            "Bytes of the reply frames.",
            |s| Some(s.bytes_received as f64),
        ),
        (
            "ciplink_session_crc_errors_total",
            "counter",
            "Modbus RTU replies with a bad CRC.",
            |s| Some(s.crc_errors as f64),
        ),
        (
            "ciplink_session_bad_frames_total",
            "counter",
            "Malformed or unexpected Modbus replies.",
            |s| Some(s.bad_frames as f64),
        ),
        (
            "ciplink_session_rtt_last_seconds",
            "gauge",
            "Round trip of the last request frame.",
            |s| s.rtt_last.map(|d| d.as_secs_f64()),
        ),
        (
            "ciplink_session_rtt_avg_seconds",
            "gauge",
            "Mean round trip of the request frames.",
            |s| s.rtt_avg.map(|d| d.as_secs_f64()),
        ),
        (
            "ciplink_session_rtt_max_seconds",
            "gauge",
            "Longest round trip of a request frame.",
            |s| s.rtt_max.map(|d| d.as_secs_f64()),
        ),
        (
            "ciplink_session_queue_depth",
            "gauge",
            "Driver requests waiting in its queue.",
            |s| Some(s.queue_depth as f64),
        ),
    ];
    for (name, kind, help, get) in session {
        let samples: Vec<(String, f64)> = plcs
            .iter()
            .filter_map(|(labels, _, s)| {
                let value = get(s.session.as_ref()?)?;
                Some((labels.clone(), value))
            })
            .collect();
        family(&mut out, name, kind, help, &samples);
    }
    out
}

// ------------------------------------------------------------------------------------------------ /status

/// The `/status` page, with the PLC names in it so the page lays out before the first refresh.
pub fn status_page(shared: &Shared) -> String {
    let names: Vec<&String> = shared.workers.keys().collect();
    // safe inside <script>: no "</script>" or "<!--" can come out of a JSON string with `<` escaped
    let names = json!(names).to_string().replace('<', "\\u003c");
    STATUS_PAGE
        .replace("[/*PLCS*/]", &names)
        .replace("0/*MAX_TAG_ERRORS*/", &MAX_TAG_ERRORS.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_are_escaped() {
        assert_eq!(label("a\"b\\c\nd"), "a\\\"b\\\\c\\nd");
    }
}
