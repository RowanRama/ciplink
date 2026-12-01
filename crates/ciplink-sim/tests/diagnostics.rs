//! Connection diagnostics (`stats()`) of every session driver against the simulators: frames, round trips, an
//! induced timeout and error, a forced reconnect, the queue, Modbus CRC and bad frames, and the hex dump.
#![allow(clippy::unwrap_used)]

use ciplink::Error;
use ciplink::cip::CipOptions;
use ciplink::logix::driver::{LogixDriver, LogixOptions};
use ciplink::modbus::{ModbusDriver, ModbusOptions};
use ciplink::prelude::*;
use ciplink::s7plus::{S7PlusDriver, S7PlusOptions};
use ciplink::session::{ConnectionState, SessionOptions, SessionStats};
use ciplink::slc::driver::SlcDriver;
use ciplink_sim::s7plus::{S7PlusFault, S7PlusSimulator};
use ciplink_sim::{Fault, FileConfig, Framing, ModbusFault, ModbusSim, Simulator, SlcConfig};
use std::sync::Mutex;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(10);

fn until(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while Instant::now() < deadline {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out waiting for {what}");
}

fn reconnecting() -> SessionOptions {
    SessionOptions {
        reconnect: true,
        reconnect_min: Duration::from_millis(10),
        reconnect_max: Duration::from_millis(80),
        keep_alive: None,
        ..SessionOptions::default()
    }
}

/// What every driver's stats show after it opened and answered a read.
fn check_healthy(s: &SessionStats) {
    assert_eq!(s.state, ConnectionState::Connected, "{s:?}");
    assert!(s.requests > 0 && s.replies > 0, "{s:?}");
    assert!(s.bytes_sent > 0 && s.bytes_received > 0, "{s:?}");
    let (last, avg, max) = (s.rtt_last.unwrap(), s.rtt_avg.unwrap(), s.rtt_max.unwrap());
    assert!(last <= max && avg <= max, "{s:?}");
    assert_eq!((s.errors, s.timeouts, s.reconnects), (0, 0, 0), "{s:?}");
    assert_eq!(
        (s.last_error.as_ref(), s.last_reconnect_cause.as_ref()),
        (None, None)
    );
    assert_eq!((s.queue_depth, s.oldest_queued), (0, None));
}

/// After a failed request that lost the link: the error, its time and the cause are kept.
fn check_failed(s: &SessionStats, error: &Error) {
    assert_eq!(s.errors, 1, "{s:?}");
    assert_eq!(s.last_error.as_deref(), Some(error.to_string().as_str()));
    assert!(s.last_error_time.is_some());
    assert!(s.last_reconnect_cause.is_some(), "{s:?}");
}

// ------------------------------------------------------------------------------------------------ Logix

fn logix_sim() -> Simulator {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tools/sim/");
    Simulator::from_file(format!("{dir}example_controller.json")).unwrap()
}

fn logix(sim: &Simulator, session: SessionOptions) -> LogixDriver {
    let options = LogixOptions {
        cip: CipOptions {
            socket_timeout: Some(Duration::from_millis(300)),
            ..CipOptions::default()
        },
        ..LogixOptions::default()
    };
    let plc = LogixDriver::with_session("192.0.2.1", options, session, sim.connector()).unwrap();
    assert!(plc.open().unwrap());
    plc
}

#[test]
fn logix_counts_frames_a_timeout_an_error_and_a_reconnect() {
    let sim = logix_sim();
    let plc = logix(&sim, reconnecting());
    assert!(plc.read(&["dint1"]).unwrap()[0].error.is_none());
    let s = plc.stats();
    check_healthy(&s);
    assert_eq!(
        s.requests, s.replies,
        "every frame of the open and the read was answered"
    );
    assert_eq!((s.crc_errors, s.bad_frames, s.rejected), (0, 0, 0));

    // a dropped reply: the read times out, fails, and the link is lost and reconnected
    sim.inject(Fault::DropReplies(1));
    let error = plc.read(&["dint1"]).unwrap_err();
    let s = plc.stats();
    assert_eq!(s.timeouts, 1, "{s:?}");
    check_failed(&s, &error);
    until("the reconnect", || plc.stats().reconnects == 1);
    let s = plc.stats();
    assert_eq!(s.state, ConnectionState::Connected);
    assert!(plc.read(&["dint1"]).unwrap()[0].error.is_none());

    // a closed connection: a second reconnect
    sim.inject(Fault::CloseConnections);
    assert!(plc.read(&["dint1"]).is_err());
    until("the second reconnect", || plc.stats().reconnects == 2);
    assert_eq!(plc.stats().errors, 2);

    plc.reset_stats();
    let s = plc.stats();
    assert_eq!(
        (s.requests, s.replies, s.errors, s.timeouts, s.reconnects),
        (0, 0, 0, 0, 0)
    );
    assert_eq!((s.last_error, s.rtt_avg), (None, None));
    assert_eq!(s.state, ConnectionState::Connected, "reset keeps the state");
}

#[test]
fn logix_stats_answer_while_a_request_is_in_flight_and_show_the_queue() {
    let sim = logix_sim();
    let plc = logix(&sim, SessionOptions::off());
    let (release, gate) = channel::<()>();
    let (held_tx, held) = channel();
    let gate = Mutex::new(Some(gate));
    sim.on_request(move |_, _| {
        if let Some(gate) = gate.lock().unwrap().take() {
            held_tx.send(()).unwrap();
            let _ = gate.recv();
        }
    });
    let first = plc.write_async(&[("dint1", ciplink::Value::DInt(1))]);
    held.recv_timeout(WAIT).unwrap();
    let second = plc.read_async(&["dint1"]);
    // the session thread is inside the write: stats() must not wait for it
    let s = plc.stats();
    release.send(()).unwrap();
    assert_eq!(s.queue_depth, 1, "{s:?}");
    assert!(s.oldest_queued.is_some());
    first.wait().unwrap();
    second.wait().unwrap();
    sim.clear_hook();
    assert_eq!(plc.stats().queue_depth, 0);
}

#[test]
fn rejected_requests_are_counted() {
    let sim = logix_sim();
    let session = SessionOptions {
        max_queue: Some(0),
        ..SessionOptions::off()
    };
    let plc = LogixDriver::with_session(
        "192.0.2.1",
        LogixOptions::default(),
        session,
        sim.connector(),
    )
    .unwrap();
    assert!(plc.read(&["dint1"]).is_err());
    let s = plc.stats();
    assert_eq!((s.rejected, s.requests, s.errors), (1, 0, 0), "{s:?}");
}

// ------------------------------------------------------------------------------------------------ SLC

#[test]
fn slc_counts_frames_and_a_timeout() {
    let sim = Simulator::new(SlcConfig {
        files: vec![FileConfig::new(7, "N", 10)],
        ..SlcConfig::default()
    })
    .unwrap();
    let d = SlcDriver::with_session(
        "192.0.2.1",
        SlcDriver::default_options(),
        reconnecting(),
        sim.connector(),
    )
    .unwrap();
    assert!(d.open().unwrap());
    assert!(d.read(&["N7:0"]).unwrap()[0].error.is_none());
    check_healthy(&d.stats());
    sim.inject(Fault::DropReplies(1));
    let error = d.read(&["N7:0"]).unwrap_err();
    let s = d.stats();
    assert_eq!(s.timeouts, 1, "{s:?}");
    check_failed(&s, &error);
    until("the reconnect", || d.stats().reconnects == 1);
}

// ------------------------------------------------------------------------------------------------ Modbus

const MODBUS: &str = r#"{"kind": "modbus", "units": [{"unit": 1, "holding": 100}]}"#;

fn modbus_options() -> ModbusOptions {
    ModbusOptions {
        socket_timeout: Duration::from_millis(300),
        ..ModbusOptions::default()
    }
}

#[test]
fn modbus_tcp_counts_a_timeout_and_a_reconnect() {
    let sim = ModbusSim::from_json(MODBUS).unwrap();
    let server = sim.serve("127.0.0.1:0", Framing::Mbap).unwrap();
    let plc = ModbusDriver::with_session(
        &format!("tcp://127.0.0.1:{}", server.port()),
        modbus_options(),
        reconnecting(),
        ciplink::modbus::modbus_connector(),
    )
    .unwrap();
    assert!(plc.open().unwrap());
    assert!(plc.read(&["hr0"]).unwrap()[0].error.is_none());
    let s = plc.stats();
    check_healthy(&s);
    assert_eq!(
        (s.requests, s.replies),
        (1, 1),
        "open sends nothing over Modbus"
    );
    assert_eq!(
        (s.bytes_sent, s.bytes_received),
        (12, 11),
        "MBAP + FC03 of one register"
    );
    sim.inject(ModbusFault::DropReplies(1));
    let error = plc.read(&["hr0"]).unwrap_err();
    let s = plc.stats();
    assert_eq!(s.timeouts, 1, "{s:?}");
    check_failed(&s, &error);
    until("the reconnect", || plc.stats().reconnects == 1);
}

#[test]
fn modbus_rtu_counts_crc_errors_and_bad_frames() {
    let sim = ModbusSim::from_json(MODBUS).unwrap();
    let plc = ModbusDriver::with_connector(
        "rtu+tcp://sim",
        modbus_options(),
        sim.connector(Framing::Rtu),
    )
    .unwrap();
    assert!(plc.open().unwrap());
    sim.inject(ModbusFault::BadCrc(1));
    let r = plc.read(&["hr0"]).unwrap();
    assert!(r[0].error.is_some(), "a bad CRC fails only its request");
    let s = plc.stats();
    assert_eq!((s.crc_errors, s.bad_frames), (1, 0), "{s:?}");
    assert_eq!(s.errors, 0, "a per-tag failure is not a failed call");
    assert!(plc.read(&["hr0"]).unwrap()[0].error.is_none());
}

// ------------------------------------------------------------------------------------------------ S7comm-plus

const S7: &str = r#"{"s7plus": {"name": "PLC_1", "dbs": [
  {"name": "Data", "number": 1, "members": {"Count": {"type": "DINT", "value": 5}}}]}}"#;

#[test]
fn s7plus_counts_frames_a_timeout_and_a_reconnect() {
    let sim = S7PlusSimulator::from_json(S7).unwrap();
    let server = sim.serve("127.0.0.1:0").unwrap();
    let d = S7PlusDriver::with_session(
        &format!("127.0.0.1:{}", server.port()),
        S7PlusOptions::default().with_socket_timeout(Some(Duration::from_millis(500))),
        reconnecting(),
    )
    .unwrap();
    assert!(d.open().unwrap());
    assert!(d.read(&["Data.Count"]).unwrap()[0].error.is_none());
    check_healthy(&d.stats());
    sim.inject(S7PlusFault::DropReplies(1));
    let error = d.read(&["Data.Count"]).unwrap_err();
    let s = d.stats();
    assert_eq!(s.timeouts, 1, "{s:?}");
    check_failed(&s, &error);
    until("the reconnect", || d.stats().reconnects == 1);
}

// ------------------------------------------------------------------------------------------------ hex dump

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct Capture;

impl log::Log for Capture {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.target() == "ciplink::traffic"
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            LINES.lock().unwrap().push(record.args().to_string());
        }
    }

    fn flush(&self) {}
}

static CAPTURE: Capture = Capture;

#[test]
fn hex_dump_logs_each_frame_with_the_endpoint_only_when_asked() {
    let _ = log::set_logger(&CAPTURE);
    log::set_max_level(log::LevelFilter::Debug);
    let sim = ModbusSim::from_json(MODBUS).unwrap();
    sim.set_registers(1, "holding", 0, &[0x1234]).unwrap();
    let plain =
        ModbusDriver::with_connector("tcp://sim", modbus_options(), sim.connector(Framing::Mbap))
            .unwrap();
    assert!(plain.open().unwrap());
    plain.read(&["hr0"]).unwrap();
    assert!(LINES.lock().unwrap().is_empty(), "off by default");

    let dumped = ModbusDriver::with_session(
        "tcp://sim",
        modbus_options(),
        SessionOptions {
            hex_dump: true,
            ..SessionOptions::off()
        },
        sim.connector(Framing::Mbap),
    )
    .unwrap();
    assert!(dumped.open().unwrap());
    dumped.read(&["hr0"]).unwrap();
    let lines = std::mem::take(&mut *LINES.lock().unwrap());
    assert_eq!(
        lines,
        [
            "tcp://sim:502 >>> 00 01 00 00 00 06 01 03 00 00 00 01",
            "tcp://sim:502 <<< 00 01 00 00 00 05 01 03 02 12 34",
        ]
    );
}
