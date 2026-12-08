//! The classic S7 driver against the S7 simulator over TCP. The simulator has its own codec: values are set and
//! checked as raw bytes here, so every test compares the driver's encoding with an independent one.
#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ciplink::prelude::*;
use ciplink::s7::{S7Driver, S7Options};
use ciplink::session::{ConnectionEvent, ConnectionState, SessionOptions, SubscribeOptions};
use ciplink::{Error, ErrorKind, Value};
use ciplink_sim::s7::{S7Area, S7Fault, S7Server, S7Simulator};

/// Invented names only.
const CONFIG: &str = r#"{"s7": {
  "pdu_size": 480,
  "order_number": "6ES7 000-0SIM0-0AB0", "firmware": [3, 2, 6],
  "module_type": "CPU SIM-2 PN/DP", "module_name": "Line_CPU", "station_name": "Line_Station",
  "serial_number": "S C-SIM000000042",
  "markers": {"size": 256, "data": {"10": "0007"}},
  "dbs": [{"number": 1, "size": 1024, "data": {"0": "3fc00000"}}, {"number": 3, "size": 16}]
}}"#;

fn start(config: &str) -> (S7Simulator, S7Server) {
    let sim = S7Simulator::from_json(config).unwrap();
    let server = sim.serve("127.0.0.1:0").unwrap();
    (sim, server)
}

fn driver_with(server: &S7Server, options: S7Options, session: SessionOptions) -> S7Driver {
    S7Driver::with_session(&format!("127.0.0.1:{}", server.port()), options, session).unwrap()
}

fn driver(server: &S7Server) -> S7Driver {
    driver_with(server, S7Options::default(), SessionOptions::off())
}

fn value(d: &S7Driver, tag: &str) -> Value {
    let r = d.read(&[tag]).unwrap().remove(0);
    assert!(r.error.is_none(), "{tag}: {:?}", r.error);
    r.value.unwrap()
}

fn write_ok(d: &S7Driver, tag: &str, v: Value) {
    let r = d.write(&[(tag, v)]).unwrap().remove(0);
    assert!(r.error.is_none(), "{tag}: {:?}", r.error);
}

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(10) {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for {what}");
}

const DB1: S7Area = S7Area::Db(1);

#[test]
fn every_type_reads_and_writes() {
    let (sim, server) = start(CONFIG);
    let d = driver(&server);
    assert!(d.open().unwrap());
    assert_eq!(d.pdu_size(), Some(480));
    assert_eq!(value(&d, "DB1.DBD0:REAL"), Value::Real(1.5));
    assert_eq!(value(&d, "MW10"), Value::UInt(7));

    // (address, bytes the simulator holds, value)
    let cases: Vec<(&str, usize, Vec<u8>, Value)> = vec![
        ("DB1.DBB20", 20, vec![0xFE], Value::USInt(254)),
        ("DB1.DBB21:SINT", 21, vec![0xFE], Value::SInt(-2)),
        ("DB1.DBW22", 22, vec![0xAB, 0xCD], Value::UInt(0xABCD)),
        (
            "DB1.DBW24:INT",
            24,
            (-300i16).to_be_bytes().to_vec(),
            Value::Int(-300),
        ),
        (
            "DB1.DBD26",
            26,
            0xDEAD_BEEFu32.to_be_bytes().to_vec(),
            Value::UDInt(0xDEAD_BEEF),
        ),
        (
            "DB1.DBD30:DINT",
            30,
            (-70_000i32).to_be_bytes().to_vec(),
            Value::DInt(-70_000),
        ),
        (
            "DB1.DBD34:REAL",
            34,
            (-2.5f32).to_be_bytes().to_vec(),
            Value::Real(-2.5),
        ),
        (
            "DB1.DBB38:LREAL",
            38,
            1e100f64.to_be_bytes().to_vec(),
            Value::LReal(1e100),
        ),
        (
            "DB1.DBB46:LINT",
            46,
            (-5i64).to_be_bytes().to_vec(),
            Value::LInt(-5),
        ),
        (
            "DB1.DBB54:CHAR",
            54,
            b"Z".to_vec(),
            Value::String("Z".into()),
        ),
        (
            "DB1.DBW56:DATE",
            56,
            12_000u16.to_be_bytes().to_vec(),
            Value::String("2022-11-09".into()),
        ),
        (
            "DB1.DBD58:TIME",
            58,
            (-1500i32).to_be_bytes().to_vec(),
            Value::DInt(-1500),
        ),
        (
            "DB1.DBD62:TOD",
            62,
            45_296_789u32.to_be_bytes().to_vec(),
            Value::String("12:34:56.789".into()),
        ),
        (
            "DB1.DBW66:S5TIME",
            66,
            vec![0x21, 0x23],
            Value::DInt(123_000),
        ),
        (
            "DB1.DBB68:DT",
            68,
            vec![0x24, 0x03, 0x15, 0x13, 0x45, 0x30, 0x12, 0x36],
            Value::String("2024-03-15T13:45:30.123".into()),
        ),
        (
            "DB1.DBW80:INT{3}",
            80,
            vec![0, 1, 0, 2, 0xFF, 0xFF],
            Value::Array(vec![Value::Int(1), Value::Int(2), Value::Int(-1)]),
        ),
    ];
    for (address, at, bytes, expected) in &cases {
        sim.set_bytes(DB1, *at, bytes).unwrap();
        assert_eq!(&value(&d, address), expected, "{address}");
    }
    // the same values written back (after zeroing) land as the same bytes
    sim.set_bytes(DB1, 20, &[0; 80]).unwrap();
    let items: Vec<(&str, Value)> = cases.iter().map(|(a, _, _, v)| (*a, v.clone())).collect();
    let results = d.write(&items).unwrap();
    assert!(results.iter().all(|r| r.error.is_none()), "{results:?}");
    for (address, at, bytes, _) in &cases {
        assert_eq!(
            &sim.bytes(DB1, *at, bytes.len()).unwrap(),
            bytes,
            "{address}"
        );
    }

    // strings: max length and length bytes, then the characters
    sim.set_bytes(DB1, 100, &[10, 3, b'a', b'b', b'c']).unwrap();
    assert_eq!(
        value(&d, "DB1.DBB100:STRING[10]"),
        Value::String("abc".into())
    );
    write_ok(&d, "DB1.DBB100:STRING[10]", Value::String("hello".into()));
    assert_eq!(
        sim.bytes(DB1, 100, 7).unwrap(),
        [10, 5, b'h', b'e', b'l', b'l', b'o']
    );
    // a write leaves the CPU's max length alone, even when the address gives another one
    write_ok(&d, "DB1.DBB100:STRING", Value::String("hi".into()));
    assert_eq!(sim.bytes(DB1, 100, 4).unwrap(), [10, 2, b'h', b'i']);
    sim.set_bytes(DB1, 120, &[0, 4]).unwrap();
    write_ok(&d, "DB1.DBB120:WSTRING[4]", Value::String("Ωx".into()));
    assert_eq!(
        sim.bytes(DB1, 120, 8).unwrap(),
        [0, 4, 0, 2, 0x03, 0xA9, 0, b'x']
    );
    assert_eq!(
        value(&d, "DB1.DBB120:WSTRING[4]"),
        Value::String("Ωx".into())
    );
    // a STRING array: each element at its own offset
    sim.set_bytes(DB1, 140, &[3, 0, 0, 0, 0, 3, 0, 0, 0, 0])
        .unwrap();
    let ab = Value::Array(vec![Value::String("a".into()), Value::String("bc".into())]);
    write_ok(&d, "DB1.DBB140:STRING[3]{2}", ab.clone());
    assert_eq!(
        sim.bytes(DB1, 140, 10).unwrap(),
        [3, 1, b'a', 0, 0, 3, 2, b'b', b'c', 0]
    );
    assert_eq!(value(&d, "DB1.DBB140:STRING[3]{2}"), ab);

    // bits: one bit of a byte, the others untouched
    sim.set_bytes(S7Area::Marker, 0, &[0b1000_0001]).unwrap();
    assert_eq!(value(&d, "M0.7"), Value::Bool(true));
    assert_eq!(value(&d, "M0.6"), Value::Bool(false));
    write_ok(&d, "M0.6", Value::Bool(true));
    write_ok(&d, "M0.0", Value::Bool(false));
    assert_eq!(sim.bytes(S7Area::Marker, 0, 1).unwrap(), [0b1100_0000]);
    write_ok(
        &d,
        "Q1.6{3}",
        Value::Array(vec![
            Value::Bool(true),
            Value::Bool(false),
            Value::Bool(true),
        ]),
    );
    assert_eq!(
        sim.bytes(S7Area::Output, 1, 2).unwrap(),
        [0b0100_0000, 0b0000_0001]
    );
    assert_eq!(
        value(&d, "Q1.6{3}"),
        Value::Array(vec![
            Value::Bool(true),
            Value::Bool(false),
            Value::Bool(true)
        ])
    );
    sim.set_bytes(S7Area::Input, 4, &[0x12, 0x34]).unwrap();
    assert_eq!(value(&d, "IW4"), Value::UInt(0x1234));
    assert_eq!(value(&d, "E4.1"), Value::Bool(true));

    // timers and counters
    sim.set_bytes(S7Area::Timer, 2 * 5, &[0x10, 0x25]).unwrap();
    assert_eq!(value(&d, "T5"), Value::DInt(2500));
    write_ok(&d, "C3", Value::Int(42));
    assert_eq!(sim.bytes(S7Area::Counter, 2 * 3, 2).unwrap(), [0x00, 0x42]);
    write_ok(&d, "T7", Value::DInt(9000));
    assert_eq!(value(&d, "T7"), Value::DInt(9000));

    // the result's data type names the type and the array length
    let r = d.read(&["DB1.DBD34:REAL", "DB1.DBW80:INT{3}"]).unwrap();
    assert_eq!(r[0].data_type.as_deref(), Some("REAL"));
    assert_eq!(r[1].data_type.as_deref(), Some("INT[3]"));
}

#[test]
fn item_errors_fail_only_their_tags() {
    let (sim, server) = start(CONFIG);
    let d = driver(&server);
    assert!(d.open().unwrap());
    sim.inject(S7Fault::ItemError {
        area: S7Area::Db(3),
        code: 0x03,
    });
    let r = d
        .read(&[
            "DB9.DBW0",
            "DB1.DBW2000",
            "DB3.DBW0",
            "MW10",
            "nonsense",
            "DB1.DBD0:REAL",
        ])
        .unwrap();
    let kinds: Vec<Option<ErrorKind>> =
        r.iter().map(|r| r.error.as_ref().map(|e| e.kind)).collect();
    assert_eq!(
        kinds,
        [
            Some(ErrorKind::NotFound),
            Some(ErrorKind::NotFound),
            Some(ErrorKind::Access),
            None,
            Some(ErrorKind::BadRequest),
            None
        ]
    );
    assert!(r[0].error.as_ref().unwrap().message.contains("0x0A"));
    assert!(
        r[1].error
            .as_ref()
            .unwrap()
            .message
            .contains("out of range")
    );
    assert_eq!(r[3].value, Some(Value::UInt(7)));
    assert_eq!(r[5].value, Some(Value::Real(1.5)));

    let w = d
        .write(&[
            ("DB3.DBW0", Value::UInt(1)),
            ("MW10", Value::UInt(8)),
            ("MW12", Value::String("x".into())),
        ])
        .unwrap();
    assert_eq!(w[0].error.as_ref().unwrap().kind, ErrorKind::Access);
    assert!(w[1].error.is_none());
    assert_eq!(w[2].error.as_ref().unwrap().kind, ErrorKind::BadValue);
    assert_eq!(sim.bytes(S7Area::Marker, 10, 2).unwrap(), [0, 8]);

    // an error class in the header fails every tag of the request, and the link stays
    sim.inject(S7Fault::HeaderError {
        class: 0x85,
        code: 0x00,
    });
    let r = d.read(&["MW10", "MW12"]).unwrap();
    assert!(
        r.iter()
            .all(|r| r.error.as_ref().unwrap().message.contains("0x8500"))
    );
    sim.clear_faults();
    assert_eq!(value(&d, "MW10"), Value::UInt(8));
    assert!(d.connected());
}

#[test]
fn a_cpu_without_put_get_answers_with_access_errors() {
    let (_sim, server) = start(r#"{"s7": {"put_get": false}}"#);
    let d = driver(&server);
    assert!(d.open().unwrap());
    let r = d.read(&["MW0"]).unwrap().remove(0);
    let e = r.error.unwrap();
    assert_eq!(e.kind, ErrorKind::Access);
    assert!(e.message.contains("PUT/GET"), "{}", e.message);
    // SZL still works
    assert!(d.cpu_info().unwrap().order_number.is_some());
}

#[test]
fn requests_are_split_by_the_negotiated_pdu_size() {
    let (sim, server) = start(r#"{"s7": {"pdu_size": 240, "markers": {"size": 1024}}}"#);
    let d = driver(&server);
    assert!(d.open().unwrap());
    assert_eq!(d.pdu_size(), Some(240));
    let floats: Vec<u8> = (0..100u32).flat_map(|i| (i as f32).to_be_bytes()).collect();
    sim.set_bytes(S7Area::Marker, 0, &floats).unwrap();
    sim.record(true);
    let r = d.read(&["MD0:REAL{100}"]).unwrap().remove(0);
    let Some(Value::Array(values)) = r.value else {
        panic!("{r:?}")
    };
    assert_eq!(values[99], Value::Real(99.0));
    let received = sim.take_received();
    assert_eq!(received.len(), 2, "400 bytes in 222 + 178");
    assert!(received.iter().all(|p| p.len() <= 240));

    // 45 word tags: 20 items per request (the default), so three requests
    let tags: Vec<String> = (0..45).map(|i| format!("MW{}", 400 + i * 2)).collect();
    let refs: Vec<&str> = tags.iter().map(String::as_str).collect();
    let r = d.read(&refs).unwrap();
    assert!(r.iter().all(|r| r.error.is_none()));
    assert_eq!(sim.take_received().len(), 3);

    // a long write goes out in pieces that each fit
    let long = "x".repeat(254);
    write_ok(&d, "MB500:STRING[254]", Value::String(long.clone()));
    let received = sim.take_received();
    assert_eq!(received.len(), 2);
    assert!(received.iter().all(|p| p.len() <= 240));
    assert_eq!(value(&d, "MB500:STRING[254]"), Value::String(long));
}

#[test]
fn replies_split_over_several_cotp_frames_are_joined() {
    let (sim, server) =
        start(r#"{"s7": {"tpdu": 128, "pdu_size": 480, "markers": {"size": 512}}}"#);
    let d = driver(&server);
    assert!(d.open().unwrap());
    let data: Vec<u8> = (0..=255).collect();
    sim.set_bytes(S7Area::Marker, 0, &data).unwrap();
    let r = d.read(&["MB0{256}"]).unwrap().remove(0);
    let expected: Vec<Value> = data.iter().map(|b| Value::USInt(*b)).collect();
    assert_eq!(r.value, Some(Value::Array(expected.clone())));
    // and requests longer than one TPDU
    let values: Vec<Value> = data.iter().rev().map(|b| Value::USInt(*b)).collect();
    write_ok(&d, "MB256{256}", Value::Array(values));
    assert_eq!(sim.bytes(S7Area::Marker, 256, 1).unwrap(), [255]);
}

#[test]
fn cpu_identity_from_szl() {
    let (_sim, server) = start(CONFIG);
    let d = driver(&server);
    assert!(d.open().unwrap());
    let info = d.cpu_info().unwrap();
    assert_eq!(info.order_number.as_deref(), Some("6ES7 000-0SIM0-0AB0"));
    assert_eq!(info.firmware.as_deref(), Some("V3.2.6"));
    assert_eq!(info.module_type.as_deref(), Some("CPU SIM-2 PN/DP"));
    assert_eq!(info.module_name.as_deref(), Some("Line_CPU"));
    assert_eq!(info.station_name.as_deref(), Some("Line_Station"));
    assert_eq!(info.serial_number.as_deref(), Some("S C-SIM000000042"));
    assert_eq!(info.pdu_size, 480);
}

#[test]
fn a_wrong_slot_is_refused() {
    // another TSAP closes the TCP connection without a COTP reply, as an S7-1500 resets it: refused too
    let (sim, server) = start(r#"{"s7": {"remote_tsap": 258}}"#);
    let d = driver(&server); // rack 0 slot 1: TSAP 0x0101
    assert!(!d.open().unwrap());
    assert!(!d.connected());
    let slot2 = driver_with(
        &server,
        S7Options {
            slot: 2,
            ..S7Options::default()
        },
        SessionOptions::off(),
    );
    assert!(slot2.open().unwrap());
    sim.inject(S7Fault::RefuseConnections);
    let again = driver_with(
        &server,
        S7Options {
            slot: 2,
            ..S7Options::default()
        },
        SessionOptions::off(),
    );
    assert!(!again.open().unwrap());
}

#[test]
fn concurrent_reads_share_requests() {
    let (sim, server) = start(CONFIG);
    let d = Arc::new(driver(&server));
    assert!(d.open().unwrap());
    // hold the first read's reply until the others are queued
    let gate = Arc::new(Mutex::new(()));
    let held = gate.lock().unwrap();
    let hook_gate = Arc::clone(&gate);
    sim.on_request(move |_| drop(hook_gate.lock().unwrap_or_else(PoisonError::into_inner)));
    let first = d.read_async(&["MW10"]);
    wait_for("the first request", || sim.requests() >= 2);
    let handles: Vec<_> = (0..5)
        .map(|i| d.read_async(&[&format!("DB1.DBW{}", i * 2)]))
        .collect();
    wait_for("the reads to queue", || d.stats().queue_depth >= 5);
    sim.record(true);
    drop(held);
    assert_eq!(first.wait().unwrap()[0].value, Some(Value::UInt(7)));
    for h in handles {
        assert!(h.wait().unwrap()[0].error.is_none());
    }
    sim.clear_hook();
    assert_eq!(
        sim.take_received().len(),
        1,
        "five queued reads in one request"
    );
}

#[test]
fn subscriptions_deliver_changes() {
    let (sim, server) = start(CONFIG);
    let d = driver(&server);
    assert!(d.open().unwrap());
    let sub = d
        .subscribe(
            &["MW10"],
            SubscribeOptions {
                interval: Duration::from_millis(20),
                deadband: None,
            },
        )
        .unwrap();
    let first = sub.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(first.results[0].value, Some(Value::UInt(7)));
    sim.set_bytes(S7Area::Marker, 10, &[0, 9]).unwrap();
    let mut seen = false;
    for _ in 0..100 {
        let Some(changes) = sub.recv_timeout(Duration::from_secs(5)) else {
            break;
        };
        if changes.results[0].value == Some(Value::UInt(9)) {
            seen = true;
            break;
        }
    }
    assert!(seen);
}

#[test]
fn keep_alive_requests_go_out_when_idle() {
    let (sim, server) = start(CONFIG);
    let session = SessionOptions {
        keep_alive: Some(Duration::from_millis(50)),
        ..SessionOptions::default()
    };
    let d = driver_with(&server, S7Options::default(), session);
    assert!(d.open().unwrap());
    let before = sim.requests();
    wait_for("keep-alive requests", || sim.requests() >= before + 2);
    assert!(d.connected());
}

#[test]
fn a_closed_connection_reconnects() {
    let (sim, server) = start(CONFIG);
    let session = SessionOptions {
        keep_alive: Some(Duration::from_millis(50)),
        reconnect_max: Duration::from_millis(200),
        ..SessionOptions::default()
    };
    let d = driver_with(&server, S7Options::default(), session);
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    d.set_connection_callback(Some(Box::new(move |e: &ConnectionEvent| {
        sink.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(e.clone());
    })));
    assert!(d.open().unwrap());
    sim.inject(S7Fault::CloseConnections);
    wait_for("the loss to be noticed", || {
        events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|e| matches!(e, ConnectionEvent::Disconnected { .. }))
    });
    wait_for("reconnect", || {
        d.connection_state() == ConnectionState::Connected && d.connected()
    });
    assert_eq!(value(&d, "MW10"), Value::UInt(7));
    assert!(d.stats().reconnects >= 1);
    d.close().unwrap();
    assert_eq!(d.connection_state(), ConnectionState::Closed);
}

#[test]
fn a_lost_reply_times_out_and_counts() {
    let (sim, server) = start(CONFIG);
    let options = S7Options {
        socket_timeout: Duration::from_millis(200),
        ..S7Options::default()
    };
    let session = SessionOptions {
        keep_alive: None,
        reconnect_max: Duration::from_millis(100),
        ..SessionOptions::default()
    };
    let d = driver_with(&server, options, session);
    assert!(d.open().unwrap());
    sim.inject(S7Fault::DropReplies(1));
    let err = d.read(&["MW10"]).unwrap_err();
    assert!(matches!(err, Error::Comm { .. }), "{err}");
    assert!(err.to_string().contains("no reply"), "{err}");
    assert_eq!(d.stats().timeouts, 1);
    wait_for("reconnect", || {
        d.connection_state() == ConnectionState::Connected
    });
    assert_eq!(value(&d, "MW10"), Value::UInt(7));
    let stats = d.stats();
    assert!(stats.requests >= stats.replies && stats.replies >= 3);
    assert!(stats.bytes_sent > 0 && stats.bytes_received > 0);
}

#[test]
fn a_link_lost_mid_write_reports_what_may_have_been_applied() {
    let (sim, server) = start(r#"{"s7": {"pdu_size": 240, "markers": {"size": 1024}}}"#);
    let options = S7Options {
        socket_timeout: Duration::from_millis(300),
        ..S7Options::default()
    };
    let d = driver_with(&server, options, SessionOptions::off());
    assert!(d.open().unwrap());
    let base = sim.requests();
    // the second write request gets no reply
    let hook_sim = sim.clone();
    sim.on_request(move |n| {
        if n == base + 1 {
            hook_sim.inject(S7Fault::DropReplies(1));
        }
    });
    let long = Value::Array(vec![Value::USInt(1); 200]);
    let r = d
        .write(&[
            ("MB0{200}", long.clone()),
            ("MB200{200}", long.clone()),
            ("MB400{200}", long),
        ])
        .unwrap();
    sim.clear_hook();
    assert!(r[0].error.is_none(), "{:?}", r[0].error);
    let second = r[1].error.as_ref().unwrap();
    assert_eq!(second.kind, ErrorKind::Comm);
    assert!(
        second.message.contains("may have been applied"),
        "{}",
        second.message
    );
    assert!(r[2].error.as_ref().unwrap().message.contains("not sent"));
    assert_eq!(sim.bytes(S7Area::Marker, 0, 200).unwrap(), [1; 200]);
    assert_eq!(sim.bytes(S7Area::Marker, 400, 200).unwrap(), [0; 200]);

    // the first reply is withheld: the write was sent, so it may have been applied (it was), not "not sent"
    sim.set_bytes(S7Area::Marker, 0, &[0; 600]).unwrap();
    assert!(d.open().unwrap());
    sim.inject(S7Fault::DropReplies(1));
    let long = Value::Array(vec![Value::USInt(2); 200]);
    let r = d
        .write(&[
            ("MB0{200}", long.clone()),
            ("MB200{200}", long.clone()),
            ("MB400{200}", long),
        ])
        .unwrap();
    let first = r[0].error.as_ref().unwrap();
    assert_eq!(first.kind, ErrorKind::Comm);
    assert!(
        first.message.contains("may have been applied"),
        "{}",
        first.message
    );
    for later in &r[1..] {
        let e = later.error.as_ref().unwrap();
        assert!(e.message.contains("not sent"), "{}", e.message);
    }
    assert_eq!(sim.bytes(S7Area::Marker, 0, 200).unwrap(), [2; 200]);
    assert_eq!(sim.bytes(S7Area::Marker, 200, 400).unwrap(), [0; 400]);

    // not connected: nothing is sent, so the call fails as a whole
    let err = d.write(&[("MB0", Value::USInt(3))]).unwrap_err();
    assert!(matches!(err, Error::Comm { .. }), "{err}");
}

#[test]
fn garbage_closes_the_connection_and_the_simulator_keeps_serving() {
    use std::io::{Read, Write};
    let (_sim, server) = start(CONFIG);
    for junk in [
        &b"\x03\x00\x00\x07\x02\xf0\x80"[..],
        &b"GET / HTTP/1.0\r\n\r\n"[..],
        &b"\x03\x00\x00\x16\x11\xe0\x00\x00\x00\x01\x00\xc0\x01\x0a\xc1\x02\x01\x00\xc2\x02\x01\x01\x03\x00\x00\x0b\x02\xf0\x80\x32\x09\x00\x00"[..],
    ] {
        let mut s = std::net::TcpStream::connect(server.addr()).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(junk).unwrap();
        let mut sink = Vec::new();
        let _ = s.read_to_end(&mut sink);
    }
    let d = driver(&server);
    assert!(d.open().unwrap());
    assert_eq!(value(&d, "MW10"), Value::UInt(7));
}

#[test]
fn a_count_of_one_is_a_list_of_one() {
    let (sim, server) = start(CONFIG);
    let d = driver(&server);
    assert!(d.open().unwrap());
    sim.set_bytes(DB1, 40, &[0x00, 0x2A, 0x01]).unwrap();
    let r = d
        .read(&["DB1.DBW40:INT{1}", "DB1.DBW40:INT", "DB1.DBX42.0{1}"])
        .unwrap();
    assert_eq!(r[0].value, Some(Value::Array(vec![Value::Int(42)])));
    assert_eq!(r[0].data_type.as_deref(), Some("INT[1]"));
    assert_eq!(r[1].value, Some(Value::Int(42)));
    assert_eq!(r[1].data_type.as_deref(), Some("INT"));
    assert_eq!(r[2].value, Some(Value::Array(vec![Value::Bool(true)])));
    write_ok(&d, "DB1.DBW40:INT{1}", Value::Array(vec![Value::Int(-2)]));
    assert_eq!(sim.bytes(DB1, 40, 2).unwrap(), [0xFF, 0xFE]);
    let r = d
        .write(&[("DB1.DBW40:INT{1}", Value::Int(5))])
        .unwrap()
        .remove(0);
    assert_eq!(r.error.unwrap().kind, ErrorKind::BadValue);
    assert_eq!(r.data_type.as_deref(), Some("INT[1]"));
    assert_eq!(
        sim.bytes(DB1, 40, 2).unwrap(),
        [0xFF, 0xFE],
        "nothing written"
    );
}

#[test]
fn invalid_dates_and_times_in_the_cpu_fail_their_tag() {
    let (sim, server) = start(CONFIG);
    let d = driver(&server);
    assert!(d.open().unwrap());
    // DTL month 13 at 100, an all-zero DT at 112, TOD 0xFFFFFFFF at 120, a valid DT at 124
    sim.set_bytes(DB1, 100, &[0x07, 0xEA, 13, 7, 2, 12, 34, 56, 0, 0, 0, 0])
        .unwrap();
    sim.set_bytes(DB1, 120, &[0xFF; 4]).unwrap();
    sim.set_bytes(DB1, 124, &[0x24, 0x03, 0x15, 0x13, 0x45, 0x30, 0x12, 0x36])
        .unwrap();
    let r = d
        .read(&[
            "DB1.DBB100:DTL",
            "DB1.DBB112:DT",
            "DB1.DBD120:TOD",
            "DB1.DBB124:DT",
        ])
        .unwrap();
    for (result, why) in r.iter().zip([
        "invalid DTL from the PLC: month 13",
        "invalid DATE_AND_TIME from the PLC: month 0",
        "invalid TIME_OF_DAY from the PLC",
    ]) {
        let e = result.error.as_ref().expect(why);
        assert_eq!(e.kind, ErrorKind::BadValue, "{}", result.tag);
        assert!(e.message.contains(why), "{}: {}", result.tag, e.message);
        assert_eq!(result.value, None);
        assert!(result.data_type.is_some());
    }
    assert_eq!(
        r[3].value,
        Some(Value::String("2024-03-15T13:45:30.123".into()))
    );
    assert!(d.connected(), "a per-tag error keeps the link");
}

#[test]
fn writes_out_of_the_type_range_are_refused() {
    let (sim, server) = start(CONFIG);
    let d = driver(&server);
    assert!(d.open().unwrap());
    let r = d
        .write(&[
            ("DB1.DBD0:REAL", Value::LReal(1e39)),
            (
                "DB1.DBB100:DTL",
                Value::String("2262-04-12T00:00:00".into()),
            ),
            ("DB1.DBW112:DATE", Value::String("2169-06-07".into())),
        ])
        .unwrap();
    for result in &r {
        assert_eq!(
            result.error.as_ref().map(|e| e.kind),
            Some(ErrorKind::BadValue),
            "{}",
            result.tag
        );
    }
    assert_eq!(
        value(&d, "DB1.DBD0:REAL"),
        Value::Real(1.5),
        "nothing written"
    );
    write_ok(&d, "DB1.DBD4:REAL", Value::LReal(f64::INFINITY));
    assert_eq!(value(&d, "DB1.DBD4:REAL"), Value::Real(f32::INFINITY));
    write_ok(&d, "DB1.DBW112:DATE", Value::String("2169-06-06".into()));
    assert_eq!(sim.bytes(DB1, 112, 2).unwrap(), [0xFF, 0xFF]);
    let last = "2262-04-11T23:47:16.854775807";
    write_ok(&d, "DB1.DBB100:DTL", Value::String(last.into()));
    assert_eq!(value(&d, "DB1.DBB100:DTL"), Value::String(last.into()));
}

#[test]
fn keep_alive_error_replies_keep_the_link() {
    // a CPU that answers Read SZL with an error, as a LOGO! or an S7-200 may
    let (sim, server) = start(r#"{"s7": {"read_szl": false}}"#);
    let session = SessionOptions {
        keep_alive: Some(Duration::from_millis(50)),
        ..SessionOptions::default()
    };
    let d = driver_with(&server, S7Options::default(), session);
    assert!(d.open().unwrap());
    let before = sim.requests();
    wait_for("keep-alive requests", || sim.requests() >= before + 3);
    assert!(d.connected());
    assert_eq!(d.stats().reconnects, 0, "no reconnect");
    assert_eq!(d.cpu_info().unwrap().order_number, None);
}
