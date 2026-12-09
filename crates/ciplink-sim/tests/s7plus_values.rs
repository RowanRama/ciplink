//! S7comm-plus values against the simulator: whole STRING, WSTRING, DATE_AND_TIME and DTL arrays in an optimized
//! and a standard block (their elements' sizes differ), and values the PLC holds that their type cannot.

use std::time::Duration;

use ciplink::prelude::*;
use ciplink::s7plus::{S7PlusDriver, S7PlusOptions};
use ciplink::session::SessionOptions;
use ciplink::{ErrorKind, Value};
use ciplink_sim::s7plus::{S7PlusServer, S7PlusSimulator};

/// The same members in an optimized and a standard block (all names invented).
fn config() -> String {
    let members = r#"{
      "S9": {"type": "ARRAY[0..1] OF STRING[9]", "value": ["abc", "defghijkl"]},
      "W": {"type": "ARRAY[1..2] OF WSTRING[5]", "value": ["hi", "wörld"]},
      "Dts": {"type": "ARRAY[0..1] OF DATE_AND_TIME",
              "value": ["2026-11-18T16:34:46.120", "1990-01-01T00:00:00.000"]},
      "Stamps": {"type": "ARRAY[0..1] OF DTL",
                 "value": ["2026-11-18T16:34:46.1", "2262-04-11T23:47:16.854775807"]},
      "Strs": {"type": "STRUCT", "members": {
        "S9": {"type": "ARRAY[0..1] OF STRING[9]", "value": ["x", "yz"]},
        "Tail": {"type": "INT", "value": 22}}},
      "Stamp": {"type": "DTL", "value": "2026-11-18T16:34:46.1"},
      "Tail": {"type": "INT", "value": 44}}"#;
    format!(
        r#"{{"s7plus": {{"dbs": [
          {{"name": "Opt", "number": 1, "members": {members}}},
          {{"name": "Std", "number": 2, "optimized": false, "members": {members}}}]}}}}"#
    )
}

fn start() -> (S7PlusSimulator, S7PlusServer) {
    let sim = S7PlusSimulator::from_json(&config()).expect("config");
    let server = sim.serve("127.0.0.1:0").expect("serve");
    (sim, server)
}

fn open(server: &S7PlusServer) -> S7PlusDriver {
    let d = S7PlusDriver::with_session(
        &format!("127.0.0.1:{}", server.port()),
        S7PlusOptions::default().with_socket_timeout(Some(Duration::from_secs(5))),
        SessionOptions::off(),
    )
    .expect("driver");
    assert!(d.open().expect("open"));
    d
}

fn read(d: &S7PlusDriver, tag: &str) -> (Value, String) {
    let r = d.read(&[tag]).expect("read").remove(0);
    match (r.value, r.data_type) {
        (Some(v), Some(t)) => (v, t),
        _ => panic!("{tag}: {:?}", r.error.map(|e| e.message)),
    }
}

fn texts(v: &[&str]) -> Value {
    Value::Array(v.iter().map(|s| Value::String((*s).into())).collect())
}

#[test]
fn whole_string_and_date_arrays_read_as_lists_in_both_block_kinds() {
    let (_sim, server) = start();
    let d = open(&server);
    for db in ["Opt", "Std"] {
        let at = |m: &str| format!("{db}.{m}");
        assert_eq!(
            read(&d, &at("S9")),
            (texts(&["abc", "defghijkl"]), "STRING[2]".into()),
            "{db}"
        );
        assert_eq!(
            read(&d, &at("W")),
            (texts(&["hi", "wörld"]), "WSTRING[2]".into()),
            "{db}"
        );
        assert_eq!(
            read(&d, &at("Dts")),
            (
                texts(&["2026-11-18T16:34:46.120", "1990-01-01T00:00:00.000"]),
                "DATE_AND_TIME[2]".into()
            ),
            "{db}"
        );
        assert_eq!(
            read(&d, &at("Stamps")),
            (
                texts(&[
                    "2026-11-18T16:34:46.100000000",
                    "2262-04-11T23:47:16.854775807"
                ]),
                "DTL[2]".into()
            ),
            "{db}"
        );
        // the same arrays inside a structure read whole, and the members after them
        let (strs, _) = read(&d, &at("Strs"));
        let Value::Struct(members) = strs else {
            panic!("{db}: a structure")
        };
        assert_eq!(members["S9"], texts(&["x", "yz"]), "{db}");
        assert_eq!(members["Tail"], Value::Int(22), "{db}");
        assert_eq!(read(&d, &at("Tail")).0, Value::Int(44), "{db}");
        // one element, and a write of one element read back whole
        assert_eq!(
            read(&d, &at("W[2]")),
            (Value::String("wörld".into()), "WSTRING".into())
        );
        let r = d
            .write(&[(at("S9[0]").as_str(), Value::String("new".into()))])
            .expect("write")
            .remove(0);
        assert!(r.error.is_none(), "{db}: {:?}", r.error);
        assert_eq!(read(&d, &at("S9")).0, texts(&["new", "defghijkl"]));
        // a whole array of strings is written element by element
        let r = d
            .write(&[(at("S9").as_str(), texts(&["a", "b"]))])
            .expect("write")
            .remove(0);
        assert_eq!(r.error.map(|e| e.kind), Some(ErrorKind::BadRequest));
    }
}

#[test]
fn values_out_of_the_type_range_are_refused() {
    let (_sim, server) = start();
    let d = open(&server);
    for late in ["2262-04-11T23:47:16.854775808", "2554-07-21T23:34:33"] {
        let r = d
            .write(&[("Opt.Stamp", Value::String(late.into()))])
            .expect("write")
            .remove(0);
        let e = r.error.expect("refused");
        assert_eq!(e.kind, ErrorKind::BadValue, "{late}");
        assert!(e.message.contains("DTL holds"), "{}", e.message);
    }
    assert_eq!(
        read(&d, "Opt.Stamp").0,
        Value::String("2026-11-18T16:34:46.100000000".into())
    );
}

#[test]
fn a_dtl_the_plc_holds_that_is_not_a_date_fails_its_tag() {
    let (_sim, server) = start();
    let d = open(&server);
    let r = d
        .write(&[("Opt.Stamp.MONTH", Value::USInt(13))])
        .expect("write")
        .remove(0);
    assert!(r.error.is_none(), "{:?}", r.error);
    let r = d.read(&["Opt.Stamp", "Opt.Tail"]).expect("read");
    let e = r[0].error.as_ref().expect("an invalid DTL");
    assert_eq!(e.kind, ErrorKind::BadValue);
    assert!(
        e.message.contains("invalid DTL from the PLC: month 13"),
        "{}",
        e.message
    );
    assert_eq!(r[0].value, None);
    assert_eq!(r[1].value, Some(Value::Int(44)));
}
