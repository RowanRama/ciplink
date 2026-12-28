//! The S7comm-plus driver (`ciplink::s7plus::S7PlusDriver`) against the S7comm-plus simulator on 127.0.0.1, end
//! to end over TLS: browse, every type, arrays and structures, batching by the PLC's limits, writes, item
//! errors, keep-alive, reconnect, async handles, subscriptions and certificate pinning.

use ciplink::CommKind;
use ciplink::prelude::*;
use ciplink::s7plus::wire::function;
use ciplink::s7plus::{S7PlusDriver, S7PlusOptions};
use ciplink::session::{ConnectionEvent, ConnectionState, SessionOptions, SubscribeOptions};
use ciplink::{Error, ErrorKind, Value};
use ciplink_sim::s7plus::{S7PlusFault, S7PlusServer, S7PlusSimulator};
use serde_json::json;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// A program with every simulated type (all names invented).
const CONFIG: &str = r#"{"s7plus": {
  "name": "PLC_Line1",
  "types": {"Recipe": {"members": {
    "Speed": "REAL", "Count": "DINT", "Name": "STRING[10]", "Flag": "BOOL"}}},
  "dbs": [
    {"name": "Line1", "number": 5, "members": {
      "Conveyor": {"type": "STRUCT", "members": {
        "Speed": {"type": "REAL", "value": 1.5}, "Running": {"type": "BOOL", "value": true}}},
      "Count": {"type": "DINT", "value": -300},
      "Items": "ARRAY[1..300] OF UINT",
      "Flags": "ARRAY[0..15] OF BOOL",
      "Grid": "ARRAY[0..3, 0..2] OF DINT",
      "Recipe": {"type": "Recipe", "members": {"Speed": {"type": "REAL", "value": 2.5}}},
      "Recipes": "ARRAY[1..3] OF Recipe",
      "Stamp": {"type": "DTL", "value": "2026-11-18T16:34:46.1"},
      "Delay": "IEC_TIMER",
      "Hidden": {"type": "INT", "hmi_accessible": false}}},
    {"name": "Types", "number": 7, "members": {
      "Bool": {"type": "BOOL", "value": true},
      "Byte": {"type": "BYTE", "value": 171},
      "Word": {"type": "WORD", "value": 4660},
      "DWord": {"type": "DWORD", "value": 3735928559},
      "LWord": {"type": "LWORD", "value": 81985529216486895},
      "SInt": {"type": "SINT", "value": -5},
      "Int": {"type": "INT", "value": -1234},
      "DInt": {"type": "DINT", "value": -123456},
      "LInt": {"type": "LINT", "value": -1234567890123},
      "USInt": {"type": "USINT", "value": 200},
      "UInt": {"type": "UINT", "value": 60000},
      "UDInt": {"type": "UDINT", "value": 4000000000},
      "ULInt": {"type": "ULINT", "value": 18000000000000000000},
      "Real": {"type": "REAL", "value": 1.5},
      "LReal": {"type": "LREAL", "value": -2.25},
      "Char": {"type": "CHAR", "value": "A"},
      "WChar": {"type": "WCHAR", "value": "Ω"},
      "Time": {"type": "TIME", "value": -5000},
      "LTime": {"type": "LTIME", "value": 1500000000},
      "S5Time": {"type": "S5TIME", "value": 2500},
      "Date": {"type": "DATE", "value": "2026-11-18"},
      "Tod": {"type": "TIME_OF_DAY", "value": "16:34:46.100"},
      "LTod": {"type": "LTOD", "value": "16:34:46.123456789"},
      "Dt": {"type": "DATE_AND_TIME", "value": "2026-11-18T16:34:46.120"},
      "Ldt": {"type": "LDT", "value": "2026-11-18T16:34:46.123456789"},
      "DbAny": {"type": "DB_ANY", "value": 5},
      "String": {"type": "STRING[10]", "value": "Mix1"},
      "WString": {"type": "WSTRING[4]", "value": "OK"},
      "Dtl": {"type": "DTL", "value": "2026-11-18T16:34:46.1"}}},
    {"name": "Classic", "number": 8, "optimized": false, "members": {
      "A": {"type": "BOOL", "value": true}, "B": "BOOL", "C": {"type": "BOOL", "value": true},
      "Level": {"type": "INT", "value": 77},
      "Pair": {"type": "STRUCT", "members": {"X": {"type": "BOOL", "value": true}, "Y": {"type": "INT", "value": 9}}}}}
  ],
  "areas": {"I": {"StartButton": {"type": "BOOL", "value": true}}, "Q": {"Motor": "BOOL"},
            "M": {"Mode": {"type": "INT", "value": 3}}}
}}"#;

fn start(config: &str) -> (S7PlusSimulator, S7PlusServer) {
    let sim = S7PlusSimulator::from_json(config).expect("config");
    let server = sim.serve("127.0.0.1:0").expect("serve");
    (sim, server)
}

fn options(pin: Option<String>) -> S7PlusOptions {
    S7PlusOptions::default()
        .with_socket_timeout(Some(Duration::from_secs(5)))
        .with_tls_fingerprint(pin)
}

fn driver(server: &S7PlusServer, session: SessionOptions) -> S7PlusDriver {
    S7PlusDriver::with_session(
        &format!("127.0.0.1:{}", server.port()),
        options(None),
        session,
    )
    .expect("driver")
}

fn open(server: &S7PlusServer) -> S7PlusDriver {
    let d = driver(server, SessionOptions::off());
    assert!(d.open().expect("open"));
    d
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

/// The function code of a recorded request PDU.
fn function_of(pdu: &[u8]) -> u16 {
    u16::from_be_bytes([pdu[4], pdu[5]])
}

/// The item count of a recorded Get/SetMultiVariables request (a VLQ32 after the 4-byte link / object ID).
fn item_count(pdu: &[u8]) -> u32 {
    let mut n = 0u32;
    for &b in &pdu[19..] {
        n = n << 7 | u32::from(b & 0x7F);
        if b & 0x80 == 0 {
            break;
        }
    }
    n
}

fn requests(sim: &S7PlusSimulator, f: u16) -> Vec<Vec<u8>> {
    sim.take_received()
        .into_iter()
        .filter(|p| function_of(p) == f)
        .collect()
}

fn value(d: &S7PlusDriver, tag: &str) -> Value {
    let r = d.read(&[tag]).expect("read").remove(0);
    r.value
        .unwrap_or_else(|| panic!("{tag}: {:?}", r.error.map(|e| e.message)))
}

fn s(text: &str) -> Value {
    Value::String(text.into())
}

/// Every elementary, string, date and time type, read, written and read again.
const TYPES: &[(&str, &str)] = &[
    ("Bool", "BOOL"),
    ("Byte", "BYTE"),
    ("Word", "WORD"),
    ("DWord", "DWORD"),
    ("LWord", "LWORD"),
    ("SInt", "SINT"),
    ("Int", "INT"),
    ("DInt", "DINT"),
    ("LInt", "LINT"),
    ("USInt", "USINT"),
    ("UInt", "UINT"),
    ("UDInt", "UDINT"),
    ("ULInt", "ULINT"),
    ("Real", "REAL"),
    ("LReal", "LREAL"),
    ("Char", "CHAR"),
    ("WChar", "WCHAR"),
    ("Time", "TIME"),
    ("LTime", "LTIME"),
    ("S5Time", "S5TIME"),
    ("Date", "DATE"),
    ("Tod", "TIME_OF_DAY"),
    ("LTod", "LTOD"),
    ("Dt", "DATE_AND_TIME"),
    ("Ldt", "LDT"),
    ("DbAny", "DB_ANY"),
    ("String", "STRING"),
    ("WString", "WSTRING"),
    ("Dtl", "DTL"),
];

#[test]
fn every_type_reads_and_writes() {
    let (sim, server) = start(CONFIG);
    let d = open(&server);
    let names: Vec<String> = TYPES.iter().map(|(n, _)| format!("Types.{n}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let read = d.read(&refs).expect("read");
    let expected = [
        Value::Bool(true),
        Value::USInt(171),
        Value::UInt(4660),
        Value::UDInt(3_735_928_559),
        Value::ULInt(81_985_529_216_486_895),
        Value::SInt(-5),
        Value::Int(-1234),
        Value::DInt(-123_456),
        Value::LInt(-1_234_567_890_123),
        Value::USInt(200),
        Value::UInt(60000),
        Value::UDInt(4_000_000_000),
        Value::ULInt(18_000_000_000_000_000_000),
        Value::Real(1.5),
        Value::LReal(-2.25),
        s("A"),
        s("Ω"),
        Value::DInt(-5000),
        Value::LInt(1_500_000_000),
        Value::DInt(2500),
        s("2026-11-18"),
        s("16:34:46.100"),
        s("16:34:46.123456789"),
        s("2026-11-18T16:34:46.120"),
        s("2026-11-18T16:34:46.123456789"),
        Value::UInt(5),
        s("Mix1"),
        s("OK"),
        s("2026-11-18T16:34:46.100000000"),
    ];
    for ((r, want), (_, type_name)) in read.iter().zip(&expected).zip(TYPES) {
        assert_eq!(r.value.as_ref(), Some(want), "{}: {:?}", r.tag, r.error);
        let data_type = r.data_type.as_deref().unwrap_or("");
        assert!(
            data_type.starts_with(type_name),
            "{}: data type {data_type}",
            r.tag
        );
    }

    let new = [
        Value::Bool(false),
        Value::USInt(0x5A),
        Value::UInt(0xBEEF),
        Value::UDInt(0x0102_0304),
        Value::ULInt(u64::MAX),
        Value::SInt(i8::MIN),
        Value::Int(i16::MAX),
        Value::DInt(i32::MIN),
        Value::LInt(i64::MIN),
        Value::USInt(1),
        Value::UInt(2),
        Value::UDInt(3),
        Value::ULInt(4),
        Value::Real(-0.5),
        Value::LReal(1e300),
        s("z"),
        s("€"),
        Value::DInt(86_400_000),
        Value::LInt(-7),
        Value::DInt(9_990_000),
        s("1999-12-31"),
        s("23:59:59.999"),
        s("00:00:00.000000001"),
        s("1999-12-31T23:59:59.990"),
        s("1970-01-01T00:00:00.000000000"),
        Value::UInt(65535),
        s("0123456789"),
        s("Größ"),
        s("2027-01-02T03:04:05.123456789"),
    ];
    let items: Vec<(&str, Value)> = refs.iter().copied().zip(new.iter().cloned()).collect();
    let written = d.write(&items).expect("write");
    for w in &written {
        assert!(w.is_ok(), "{}: {:?}", w.tag, w.error);
    }
    let read = d.read(&refs).expect("read back");
    for (r, want) in read.iter().zip(&new) {
        assert_eq!(r.value.as_ref(), Some(want), "{}: {:?}", r.tag, r.error);
    }
    // the simulator holds what the driver wrote
    assert_eq!(sim.value("Types.WString").expect("value"), json!("Größ"));
    assert_eq!(
        sim.value("Types.Dt").expect("value"),
        json!("1999-12-31T23:59:59.990")
    );
    assert_eq!(sim.value("Types.LWord").expect("value"), json!(u64::MAX));
}

#[test]
fn arrays_structures_areas_and_classic_blocks_read() {
    let (sim, server) = start(CONFIG);
    sim.set_value("Line1.Items[300]", &json!(42)).expect("set");
    sim.set_value("Line1.Flags[4]", &json!(true)).expect("set");
    sim.set_value("Line1.Grid[2,1]", &json!(-9)).expect("set");
    sim.set_value("Line1.Recipes[2].Name", &json!("Two"))
        .expect("set");
    sim.set_value("Line1.Delay", &json!({"PT": 5000, "IN": true, "Q": true}))
        .expect("set");
    let d = open(&server);

    // whole arrays and elements (index by the declared lower bound)
    let Value::Array(items) = value(&d, "Line1.Items") else {
        panic!("Items is an array")
    };
    assert_eq!(items.len(), 300);
    assert_eq!(items[299], Value::UInt(42));
    assert_eq!(value(&d, "Line1.Items[300]"), Value::UInt(42));
    assert_eq!(
        d.read(&["Line1.Items"]).expect("read")[0]
            .data_type
            .as_deref(),
        Some("UINT[300]")
    );
    let Value::Array(flags) = value(&d, "Line1.Flags") else {
        panic!("Flags is an array")
    };
    assert_eq!(flags.len(), 16);
    assert_eq!(flags[4], Value::Bool(true));
    assert_eq!(flags.iter().filter(|f| **f == Value::Bool(true)).count(), 1);
    assert_eq!(value(&d, "Line1.Flags[4]"), Value::Bool(true));
    // elements of multi-dimensional arrays: one index LID into the flat order, last dimension fastest
    assert_eq!(value(&d, "Line1.Grid[2,1]"), Value::DInt(-9));
    let Value::Array(grid) = value(&d, "Line1.Grid") else {
        panic!("Grid is an array")
    };
    assert_eq!(grid[2 * 3 + 1], Value::DInt(-9), "last dimension fastest");
    let w = d
        .write(&[("Line1.Grid[1,2]", Value::DInt(77))])
        .expect("write");
    assert!(w[0].error.is_none(), "{:?}", w[0].error);
    let Value::Array(grid) = value(&d, "Line1.Grid") else {
        panic!("Grid is an array")
    };
    assert_eq!(grid[3 + 2], Value::DInt(77));

    // structures: members, whole structs, arrays of structs, system types
    assert_eq!(value(&d, "Line1.Conveyor.Speed"), Value::Real(1.5));
    assert_eq!(value(&d, "\"Line1\".Conveyor.Running"), Value::Bool(true));
    let Value::Struct(conveyor) = value(&d, "Line1.Conveyor") else {
        panic!("Conveyor is a struct")
    };
    assert_eq!(conveyor["Speed"], Value::Real(1.5));
    assert_eq!(conveyor["Running"], Value::Bool(true));
    assert_eq!(value(&d, "Line1.Recipe.Speed"), Value::Real(2.5));
    assert_eq!(value(&d, "Line1.Recipes[2].Name"), s("Two"));
    let Value::Struct(recipe) = value(&d, "Line1.Recipes[2]") else {
        panic!("an element of a struct array is a struct")
    };
    assert_eq!(recipe["Name"], s("Two"));
    // a whole array of structures: one value per element
    let Value::Array(recipes) = value(&d, "Line1.Recipes") else {
        panic!("Recipes is an array")
    };
    assert_eq!(recipes.len(), 3);
    assert_eq!(recipes[1], Value::Struct(recipe));
    let Value::Struct(timer) = value(&d, "Line1.Delay") else {
        panic!("IEC_TIMER is a struct")
    };
    assert_eq!(timer["PT"], Value::DInt(5000));
    assert_eq!(timer["IN"], Value::Bool(true));
    assert_eq!(timer["Q"], Value::Bool(true));
    assert_eq!(timer["RU"], Value::Bool(false));
    assert_eq!(value(&d, "Line1.Delay.PT"), Value::DInt(5000));
    assert_eq!(value(&d, "Line1.Stamp.MONTH"), Value::USInt(11));
    assert_eq!(
        value(&d, "line1.stamp.year"),
        Value::UInt(2026),
        "case-insensitive"
    );

    // the I, Q and M areas and a standard-access (classic) block
    assert_eq!(value(&d, "StartButton"), Value::Bool(true));
    assert_eq!(value(&d, "Motor"), Value::Bool(false));
    assert_eq!(value(&d, "Mode"), Value::Int(3));
    assert_eq!(value(&d, "Classic.C"), Value::Bool(true));
    assert_eq!(value(&d, "Classic.B"), Value::Bool(false));
    assert_eq!(value(&d, "Classic.Level"), Value::Int(77));
    let Value::Struct(pair) = value(&d, "Classic.Pair") else {
        panic!("Pair is a struct")
    };
    assert_eq!(pair["X"], Value::Bool(true));
    assert_eq!(pair["Y"], Value::Int(9));
    let classic_bool = d
        .data_types()
        .values()
        .find_map(|t| t.members.get("X").map(|m| m.softdatatype));
    assert_eq!(
        classic_bool,
        Some(1),
        "a STRUCT in a standard block has BOOL bits"
    );
    assert_eq!(
        value(&d, "Line1.Hidden"),
        Value::Int(0),
        "not HMI accessible but readable"
    );

    // browse results
    let tags = d.tags();
    assert_eq!(
        tags.keys().map(String::as_str).collect::<Vec<_>>(),
        ["Line1", "Types", "Classic", "StartButton", "Motor", "Mode"]
    );
    assert!(d.data_types().contains_key("DTL"));
    let list = d.tag_list().expect("tag list");
    let hidden = list
        .iter()
        .find(|s| s.name == "Line1.Hidden")
        .expect("Hidden");
    assert!(!hidden.hmi_accessible);
    assert!(list.iter().any(|s| s.name == "Line1.Recipes[3].Flag"));
    assert!(list.iter().any(|s| s.name == "Types.Dtl"));
    let info = d.get_tag_info("Line1.Conveyor.Speed").expect("info");
    assert_eq!(info.type_name, "REAL");
    assert_ne!(info.crc, 0);
    assert_eq!(d.name().as_deref(), Some("PLC_Line1"));
    let cpu = d.get_plc_info().expect("plc info");
    assert_eq!(cpu.firmware.as_deref(), Some("V3.1.3"));
    assert_eq!(cpu.project.as_deref(), Some("Demo_Line"));
    assert_eq!(cpu.protection_level, Some(0));
    d.close().expect("close");
}

#[test]
fn arrays_and_structure_members_are_written() {
    let (sim, server) = start(CONFIG);
    let d = open(&server);
    let grid: Vec<Value> = (0..12).map(Value::DInt).collect();
    let w = d
        .write(&[
            ("Line1.Items[1]", Value::UInt(11)),
            ("Line1.Flags[15]", Value::Bool(true)),
            ("Line1.Grid", Value::Array(grid.clone())),
            ("Line1.Recipes[3].Name", s("Three")),
            ("Line1.Recipes[3].Flag", Value::Bool(true)),
            ("Line1.Conveyor.Running", Value::Bool(false)),
            ("Line1.Stamp", s("2030-01-02T03:04:05")),
            ("Line1.Delay.PT", Value::DInt(1234)),
            ("Classic.B", Value::Bool(true)),
            ("Classic.Pair.Y", Value::Int(-1)),
            ("Motor", Value::Bool(true)),
            ("Mode", Value::Int(-3)),
        ])
        .expect("write");
    for r in &w {
        assert!(r.is_ok(), "{}: {:?}", r.tag, r.error);
    }
    assert_eq!(sim.value("Line1.Items[1]").expect("v"), json!(11));
    assert_eq!(sim.value("Line1.Flags[15]").expect("v"), json!(true));
    assert_eq!(sim.value("Line1.Grid[3,2]").expect("v"), json!(11));
    assert_eq!(
        sim.value("Line1.Recipes[3].Name").expect("v"),
        json!("Three")
    );
    assert_eq!(sim.value("Line1.Recipes[3].Flag").expect("v"), json!(true));
    assert_eq!(
        sim.value("Line1.Conveyor.Running").expect("v"),
        json!(false)
    );
    assert_eq!(sim.value("Line1.Stamp.YEAR").expect("v"), json!(2030));
    assert_eq!(
        sim.value("Line1.Stamp.WEEKDAY").expect("v"),
        json!(4),
        "Wednesday"
    );
    assert_eq!(sim.value("Line1.Delay.PT").expect("v"), json!(1234));
    assert_eq!(sim.value("Classic.B").expect("v"), json!(true));
    assert_eq!(
        sim.value("Classic.A").expect("v"),
        json!(true),
        "neighbour bit kept"
    );
    assert_eq!(sim.value("Classic.Pair.Y").expect("v"), json!(-1));
    assert_eq!(sim.value("Motor").expect("v"), json!(true));
    assert_eq!(sim.value("Mode").expect("v"), json!(-3));
    assert_eq!(value(&d, "Line1.Grid"), Value::Array(grid));
}

#[test]
fn per_item_errors_leave_the_other_items_alone() {
    let (sim, server) = start(CONFIG);
    let d = open(&server);
    sim.inject(S7PlusFault::ItemError {
        tag: "Line1.Count".into(),
        code: 0x8104_8800_0000_FF80,
    });
    sim.record(true);
    let r = d
        .read(&[
            "Line1.Conveyor.Speed",
            "Line1.Count",
            "Line1.Nope",
            "Line1.Items[301]",
            "Line1.Items[0]",
            "Line1.Recipes[4].Speed",
            "Line1.Items[x]",
            "Mode",
        ])
        .expect("read");
    assert_eq!(r[0].value, Some(Value::Real(1.5)));
    assert_eq!(r[1].error_kind(), Some(ErrorKind::Device));
    let message = &r[1].error.as_ref().expect("error").message;
    assert!(message.contains("0x810488000000FF80"), "{message}");
    for r in &r[2..6] {
        assert_eq!(r.error_kind(), Some(ErrorKind::NotFound), "{}", r.tag);
    }
    assert!(r[6].error.is_some());
    assert_eq!(r[7].value, Some(Value::Int(3)));
    let reads = requests(&sim, function::GET_MULTI_VARIABLES);
    assert_eq!(reads.len(), 1);
    assert_eq!(item_count(&reads[0]), 3, "bad names are not sent");

    let w = d
        .write(&[
            ("Line1.Count", Value::DInt(1)),
            ("Line1.Conveyor.Speed", Value::Real(3.0)),
            ("Types.Int", Value::DInt(70_000)),
            ("Types.String", s("much too long")),
            ("Line1.Conveyor", Value::Struct(Default::default())),
            ("Line1.Flags", Value::Array(vec![Value::Bool(true); 16])),
            ("Types.Bool", s("yes")),
            ("Line1.Nope", Value::Int(1)),
        ])
        .expect("write");
    assert_eq!(w[0].error_kind(), Some(ErrorKind::Device));
    assert!(w[1].is_ok(), "{:?}", w[1].error);
    assert_eq!(w[2].error_kind(), Some(ErrorKind::BadValue));
    assert_eq!(w[3].error_kind(), Some(ErrorKind::BadValue));
    assert_eq!(w[4].error_kind(), Some(ErrorKind::BadValue));
    let message = &w[4].error.as_ref().expect("error").message;
    assert!(message.contains("member Speed is missing"), "{message}");
    assert_eq!(w[5].error_kind(), Some(ErrorKind::BadRequest));
    assert_eq!(w[6].error_kind(), Some(ErrorKind::BadValue));
    assert_eq!(w[7].error_kind(), Some(ErrorKind::NotFound));
    assert_eq!(sim.value("Line1.Conveyor.Speed").expect("v"), json!(3.0));
    let writes = requests(&sim, function::SET_MULTI_VARIABLES);
    assert_eq!(writes.len(), 1);
    assert_eq!(
        item_count(&writes[0]),
        2,
        "only the encodable items are sent"
    );
    assert!(d.connected());
}

#[test]
fn reads_and_writes_are_split_by_the_plc_limits() {
    let config = CONFIG.replace(
        r#""name": "PLC_Line1","#,
        r#""name": "PLC_Line1", "max_read": 30, "max_write": 20,"#,
    );
    let (sim, server) = start(&config);
    let d = open(&server);
    let cpu = d.get_plc_info().expect("info");
    assert_eq!((cpu.max_read, cpu.max_write), (30, 20));
    let names: Vec<String> = (1..=250)
        .map(|i| format!("Line1.Items[{}]", (i % 300) + 1))
        .collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let items: Vec<(&str, Value)> = refs
        .iter()
        .enumerate()
        .map(|(i, n)| (*n, Value::UInt(i as u16)))
        .collect();
    sim.record(true);
    let w = d.write(&items).expect("write");
    assert!(w.iter().all(|r| r.is_ok()));
    let writes = requests(&sim, function::SET_MULTI_VARIABLES);
    let sizes: Vec<u32> = writes.iter().map(|p| item_count(p)).collect();
    assert_eq!(sizes.iter().sum::<u32>(), 250);
    assert!(sizes.iter().all(|&n| n <= 20), "{sizes:?}");
    let r = d.read(&refs).expect("read");
    assert_eq!(r.len(), 250);
    for (i, r) in r.iter().enumerate() {
        assert_eq!(r.value, Some(Value::UInt(i as u16)), "{}", r.tag);
    }
    let reads = requests(&sim, function::GET_MULTI_VARIABLES);
    let sizes: Vec<u32> = reads.iter().map(|p| item_count(p)).collect();
    assert_eq!(sizes, [30, 30, 30, 30, 30, 30, 30, 30, 10]);
}

#[test]
fn more_than_100_tags_with_the_default_limit() {
    let (sim, server) = start(CONFIG);
    let d = open(&server);
    let names: Vec<String> = (1..=300).map(|i| format!("Line1.Items[{i}]")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    sim.record(true);
    let r = d.read(&refs).expect("read");
    assert!(r.iter().all(|r| r.value == Some(Value::UInt(0))));
    let sizes: Vec<u32> = requests(&sim, function::GET_MULTI_VARIABLES)
        .iter()
        .map(|p| item_count(p))
        .collect();
    assert_eq!(sizes, [100, 100, 100]);
}

#[test]
fn concurrent_async_reads_share_requests_and_writes_keep_their_order() {
    let (sim, server) = start(CONFIG);
    let d = open(&server);
    sim.record(true);
    // hold the first read in the simulator until the others are queued behind it
    let (release, gate) = std::sync::mpsc::channel::<()>();
    let (held_tx, held) = std::sync::mpsc::channel();
    let mut armed = true;
    sim.on_request(move |_| {
        if std::mem::take(&mut armed) {
            let _ = held_tx.send(());
            let _ = gate.recv();
        }
    });
    let first = d.read_async(&["Line1.Count"]);
    held.recv_timeout(Duration::from_secs(5))
        .expect("first read held");
    let handles: Vec<_> = ["Line1.Conveyor.Speed", "Mode", "Line1.Count"]
        .iter()
        .map(|t| d.read_async(&[t]))
        .collect();
    let write = d.write_async(&[("Line1.Count", Value::DInt(5))]);
    let after = d.read_async(&["Line1.Count"]);
    release.send(()).expect("release");
    assert_eq!(
        first.wait().expect("first")[0].value,
        Some(Value::DInt(-300))
    );
    let values: Vec<Option<Value>> = handles
        .into_iter()
        .map(|h| h.wait().expect("read").remove(0).value)
        .collect();
    assert_eq!(
        values,
        [
            Some(Value::Real(1.5)),
            Some(Value::Int(3)),
            Some(Value::DInt(-300))
        ]
    );
    assert!(write.wait().expect("write")[0].is_ok());
    assert_eq!(after.wait().expect("after")[0].value, Some(Value::DInt(5)));
    let sizes: Vec<u32> = requests(&sim, function::GET_MULTI_VARIABLES)
        .iter()
        .map(|p| item_count(p))
        .collect();
    assert_eq!(sizes, [1, 3, 1], "the three queued reads are one request");
}

#[test]
fn subscriptions_deliver_changes() {
    let (sim, server) = start(CONFIG);
    let d = open(&server);
    let sub = d
        .subscribe(
            &["Line1.Count", "Mode"],
            SubscribeOptions {
                interval: Duration::from_millis(30),
                deadband: None,
            },
        )
        .expect("subscribe");
    let first = sub.recv_timeout(Duration::from_secs(5)).expect("first");
    assert_eq!(first.results.len(), 2);
    sim.set_value("Line1.Count", &json!(17)).expect("set");
    let started = Instant::now();
    loop {
        let changes = sub.recv_timeout(Duration::from_secs(5)).expect("change");
        if let Some(r) = changes.results.iter().find(|r| r.tag == "Line1.Count") {
            assert_eq!(r.value, Some(Value::DInt(17)));
            assert_eq!(changes.results.len(), 1, "Mode did not change");
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(5));
    }
    sub.close();
}

#[test]
fn keep_alive_requests_go_out_when_idle() {
    let (sim, server) = start(CONFIG);
    let session = SessionOptions {
        keep_alive: Some(Duration::from_millis(50)),
        ..SessionOptions::off()
    };
    let d = driver(&server, session);
    assert!(d.open().expect("open"));
    sim.record(true);
    let mut keep_alives = 0;
    wait_for("three keep-alives", || {
        keep_alives += requests(&sim, function::GET_VAR_SUB_STREAMED).len();
        keep_alives >= 3
    });
    assert!(d.connected());
    assert_eq!(value(&d, "Line1.Count"), Value::DInt(-300));
}

fn events(d: &S7PlusDriver) -> Arc<Mutex<Vec<ConnectionEvent>>> {
    let events = Arc::new(Mutex::new(Vec::new()));
    let e = Arc::clone(&events);
    d.set_connection_callback(Some(Box::new(move |ev: &ConnectionEvent| {
        e.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(ev.clone());
    })));
    events
}

#[test]
fn a_closed_connection_reconnects_without_browsing_again() {
    let (sim, server) = start(CONFIG);
    let session = SessionOptions {
        keep_alive: Some(Duration::from_millis(50)),
        ..S7PlusOptions::default_session()
    };
    let d = driver(&server, session);
    let events = events(&d);
    assert!(d.open().expect("open"));
    sim.record(true);
    sim.inject(S7PlusFault::CloseConnections);
    wait_for("the keep-alive to notice", || {
        events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|e| matches!(e, ConnectionEvent::Disconnected { .. }))
    });
    wait_for("reconnect", || {
        d.connection_state() == ConnectionState::Connected && d.connected()
    });
    assert_eq!(value(&d, "Line1.Count"), Value::DInt(-300));
    let received = sim.take_received();
    assert!(
        received
            .iter()
            .any(|p| function_of(p) == function::CREATE_OBJECT),
        "a new session"
    );
    assert!(
        !received.iter().any(|p| function_of(p) == function::EXPLORE),
        "the symbol table was kept"
    );
    // a program change (new session version) is browsed again on the next reconnect
    sim.change_program();
    sim.inject(S7PlusFault::CloseConnections);
    wait_for("reconnect after a download", || {
        sim.take_received()
            .iter()
            .any(|p| function_of(p) == function::EXPLORE)
    });
    wait_for("connected", || {
        d.connection_state() == ConnectionState::Connected
    });
    assert_eq!(value(&d, "Line1.Conveyor.Speed"), Value::Real(1.5));
    assert!(d.tags_version() >= 2, "the new table differs");
    d.close().expect("close");
    assert_eq!(d.connection_state(), ConnectionState::Closed);
}

#[test]
fn requests_fail_fast_while_the_plc_refuses_and_recover_after() {
    let (sim, server) = start(CONFIG);
    let session = SessionOptions {
        keep_alive: None,
        reconnect_max: Duration::from_millis(200),
        ..S7PlusOptions::default_session()
    };
    let d = driver(&server, session);
    assert!(d.open().expect("open"));
    sim.inject(S7PlusFault::RefuseConnections);
    sim.inject(S7PlusFault::CloseConnections);
    let err = d.read(&["Line1.Count"]).expect_err("lost");
    assert!(matches!(err, Error::Comm { .. }), "{err}");
    wait_for("reconnecting", || {
        d.connection_state() == ConnectionState::Reconnecting
    });
    assert!(matches!(d.read(&["Line1.Count"]), Err(Error::Comm { .. })));
    sim.clear_faults();
    wait_for("reconnect", || {
        d.connection_state() == ConnectionState::Connected
    });
    assert_eq!(value(&d, "Line1.Count"), Value::DInt(-300));
}

#[test]
fn error_pdus_and_negative_system_events_drop_the_link() {
    let (sim, server) = start(CONFIG);
    let session = SessionOptions {
        keep_alive: None,
        ..S7PlusOptions::default_session()
    };
    let d = driver(&server, session);
    let events = events(&d);
    assert!(d.open().expect("open"));

    // a system event with a non-negative return value is ignored
    sim.inject(S7PlusFault::SystemEvent { return_value: 0 });
    assert_eq!(value(&d, "Line1.Count"), Value::DInt(-300));

    sim.inject(S7PlusFault::ErrorPdu);
    assert!(matches!(d.read(&["Line1.Count"]), Err(Error::Comm { .. })));
    wait_for("reconnect", || {
        d.connection_state() == ConnectionState::Connected
    });
    assert_eq!(value(&d, "Line1.Count"), Value::DInt(-300));

    sim.inject(S7PlusFault::SystemEvent { return_value: -1 });
    assert!(matches!(d.read(&["Line1.Count"]), Err(Error::Comm { .. })));
    wait_for("reconnect", || {
        d.connection_state() == ConnectionState::Connected
    });
    assert_eq!(value(&d, "Line1.Count"), Value::DInt(-300));
    let disconnects = events
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter(|e| matches!(e, ConnectionEvent::Disconnected { .. }))
        .count();
    assert_eq!(disconnects, 2);
}

#[test]
fn a_lost_reply_times_out_and_reconnects() {
    let (sim, server) = start(CONFIG);
    let d = S7PlusDriver::with_session(
        &format!("127.0.0.1:{}", server.port()),
        options(None).with_socket_timeout(Some(Duration::from_millis(300))),
        SessionOptions {
            keep_alive: None,
            ..S7PlusOptions::default_session()
        },
    )
    .expect("driver");
    assert!(d.open().expect("open"));
    sim.inject(S7PlusFault::DropReplies(1));
    assert!(matches!(d.read(&["Line1.Count"]), Err(Error::Comm { .. })));
    wait_for("reconnect", || {
        d.connection_state() == ConnectionState::Connected
    });
    assert_eq!(value(&d, "Line1.Count"), Value::DInt(-300));
}

#[test]
fn a_program_change_heals_reads_and_fails_one_write() {
    let (sim, server) = start(CONFIG);
    let d = open(&server);
    let version = d.tags_version();
    sim.change_program();
    sim.record(true);
    // the first member of the first DB (Line1.Conveyor) got a new CRC
    let r = d.read(&["Line1.Conveyor.Speed", "Mode"]).expect("read");
    assert_eq!(r[0].value, Some(Value::Real(1.5)), "{:?}", r[0].error);
    assert_eq!(r[1].value, Some(Value::Int(3)));
    assert_eq!(d.tags_version(), version + 1);
    assert!(
        sim.take_received()
            .iter()
            .any(|p| function_of(p) == function::EXPLORE)
    );
    sim.change_program();
    let w = d
        .write(&[("Line1.Conveyor.Speed", Value::Real(4.0))])
        .expect("write");
    assert_eq!(w[0].error_kind(), Some(ErrorKind::TableChanged));
    let w = d
        .write(&[("Line1.Conveyor.Speed", Value::Real(4.0))])
        .expect("write");
    assert!(w[0].is_ok(), "{:?}", w[0].error);
    assert_eq!(sim.value("Line1.Conveyor.Speed").expect("v"), json!(4.0));
}

#[test]
fn the_certificate_can_be_pinned() {
    let (sim, server) = start(CONFIG);
    let path = format!("127.0.0.1:{}", server.port());
    let pin = sim.fingerprint().to_lowercase().replace(':', "");
    let d = S7PlusDriver::with_session(&path, options(Some(pin)), SessionOptions::off())
        .expect("driver");
    assert!(d.open().expect("pinned open"));
    assert_eq!(d.certificate_fingerprint(), Some(sim.fingerprint()));
    d.close().expect("close");

    let other = S7PlusSimulator::from_json(CONFIG)
        .expect("config")
        .fingerprint();
    let d = S7PlusDriver::with_session(&path, options(Some(other.clone())), SessionOptions::off())
        .expect("driver");
    let err = d.open().expect_err("wrong pin");
    assert!(
        matches!(&err, Error::Comm { message: m, kind: CommKind::Tls } if m.contains("does not match") && m.contains(&other)),
        "{err}"
    );
    assert!(!d.connected());
    assert_eq!(
        d.certificate_fingerprint(),
        Some(sim.fingerprint()),
        "the refused certificate is shown for trust on first use"
    );

    // no pin: anything is accepted and the fingerprint is exposed
    let d = open(&server);
    assert_eq!(d.certificate_fingerprint(), Some(sim.fingerprint()));
}

#[test]
fn a_refused_connection_opens_false() {
    let (sim, server) = start(CONFIG);
    sim.inject(S7PlusFault::RefuseConnections);
    let d = driver(&server, SessionOptions::off());
    assert!(!d.open().expect("open"));
    assert!(!d.connected());
}

#[test]
fn close_deletes_the_session() {
    let (sim, server) = start(CONFIG);
    let d = open(&server);
    sim.record(true);
    d.close().expect("close");
    let received = sim.take_received();
    assert_eq!(
        received.iter().map(|p| function_of(p)).collect::<Vec<_>>(),
        [function::DELETE_OBJECT]
    );
    wait_for("the connection to end", || sim.connections() == 0);
    assert!(matches!(d.read(&["Line1.Count"]), Err(Error::Comm { .. })));
}

#[test]
fn the_sequence_number_wraps_as_the_simulator_expects() {
    // the simulator closes the connection on any sequence or integrity mismatch; 65,535 requests take the
    // sequence number past 0xFFFF (to 1, skipping 0)
    let (sim, server) = start(CONFIG);
    let d = open(&server);
    let start = sim.requests();
    while sim.requests() - start < 65_600 {
        assert_eq!(value(&d, "Mode"), Value::Int(3));
    }
    assert!(d.connected());
    assert_eq!(sim.connections(), 1, "no reconnect");
}

#[test]
fn failed_items_with_a_negative_return_value_keep_the_link() {
    let (sim, server) = start(CONFIG);
    let d = open(&server);
    sim.inject(S7PlusFault::NegativeItemErrors);
    sim.inject(S7PlusFault::ItemError {
        tag: "Line1.Count".into(),
        code: 0x8104_8800_0000_FF80,
    });
    let w = d
        .write(&[
            ("Line1.Count", Value::DInt(1)),
            ("Line1.Conveyor.Speed", Value::Real(4.0)),
        ])
        .expect("write keeps the item results");
    assert_eq!(w[0].error_kind(), Some(ErrorKind::Device));
    assert!(w[1].is_ok(), "{:?}", w[1].error);
    assert_eq!(sim.value("Line1.Conveyor.Speed").expect("v"), json!(4.0));
    let r = d
        .read(&["Line1.Count", "Line1.Conveyor.Speed"])
        .expect("read keeps the item results");
    assert_eq!(r[0].error_kind(), Some(ErrorKind::Device));
    assert_eq!(r[1].value, Some(Value::Real(4.0)));
    assert!(d.connected());
    d.close().expect("close");
}

/// FBs, a large array of structures and comments (all names invented).
const PROGRAM: &str = r#"{"s7plus": {
  "max_read": 5,
  "max_struct_array_bytes": 40,
  "types": {"Part": {"members": {"Weight": "REAL", "Count": "DINT"}}},
  "fbs": {
    "Valve": {"members": {"Open": "BOOL", "Position": "REAL"}},
    "Pump": {"members": {
      "Speed": "INT",
      "Inlet": "Valve",
      "Last": "Part",
      "Stamp": "DTL"}}},
  "dbs": [{"name": "Plant", "number": 3, "comment": "Pumps of line 1", "members": {
    "Pump1": "Pump",
    "Parts": "ARRAY[1..12] OF Part",
    "Few": "ARRAY[0..1] OF Part"}}]
}}"#;

#[test]
fn a_large_array_of_structures_is_read_element_by_element() {
    let (sim, server) = start(PROGRAM);
    sim.set_value("Plant.Parts[12].Count", &json!(12))
        .expect("set");
    sim.set_value("Plant.Parts[1].Weight", &json!(0.5))
        .expect("set");
    sim.set_value("Plant.Few[1].Count", &json!(7)).expect("set");
    let d = open(&server);
    sim.record(true);
    let r = d.read(&["Plant.Parts", "Plant.Few"]).expect("read");
    let Some(Value::Array(parts)) = &r[0].value else {
        panic!("Parts: {:?}", r[0].error)
    };
    assert_eq!(parts.len(), 12);
    let Value::Struct(first) = &parts[0] else {
        panic!("a struct")
    };
    assert_eq!(first["Weight"], Value::Real(0.5));
    let Value::Struct(last) = &parts[11] else {
        panic!("a struct")
    };
    assert_eq!(last["Count"], Value::DInt(12));
    assert_eq!(r[0].data_type.as_deref(), Some("Part[12]"));
    // the small array came whole in the first request
    let Some(Value::Array(few)) = &r[1].value else {
        panic!("Few: {:?}", r[1].error)
    };
    assert_eq!(few.len(), 2);
    // one request with both, then the 12 elements in requests of the PLC's max_read (5)
    let sizes: Vec<u32> = requests(&sim, function::GET_MULTI_VARIABLES)
        .iter()
        .map(|p| item_count(p))
        .collect();
    assert_eq!(sizes, vec![2, 5, 5, 2]);
    // an element that fails fails the array, with the element named
    sim.inject(S7PlusFault::ItemError {
        tag: "Plant.Parts[3]".into(),
        code: 0x8104_8800_0000_FF80,
    });
    let r = d.read(&["Plant.Parts"]).expect("read");
    let e = r[0].error.as_ref().expect("an error");
    assert_eq!(e.kind, ErrorKind::Device);
    assert!(e.message.contains("Plant.Parts[3]"), "{}", e.message);
    d.close().expect("close");
}

/// The same value with every leaf changed.
fn varied(v: &Value) -> Value {
    match v {
        Value::Struct(m) => Value::Struct(m.iter().map(|(k, v)| (k.clone(), varied(v))).collect()),
        Value::Array(items) => Value::Array(items.iter().map(varied).collect()),
        Value::Bool(b) => Value::Bool(!b),
        Value::Int(i) => Value::Int(i + 21),
        Value::Real(r) => Value::Real(r + 0.5),
        Value::String(t) if t.contains('T') => s("2027-03-04T05:06:07.000000008"),
        Value::String(t) => s(&format!("{t}ab")),
        other => panic!("{other:?}"),
    }
}

#[test]
fn whole_structures_are_written_in_both_block_kinds() {
    let members = r#"{"Unit": "Unit", "Units": "ARRAY[0..2] OF Unit", "Stamps": "ARRAY[0..1] OF DTL",
        "Loose": {"type": "STRUCT", "members": {"A": "BOOL", "B": "BOOL", "N": "INT", "Bits": "ARRAY[0..8] OF BOOL"}}}"#;
    let (sim, server) = start(&format!(
        r#"{{"s7plus": {{
        "types": {{"Axis": {{"members": {{"Pos": "INT", "Ready": "BOOL"}}}},
                  "Unit": {{"members": {{"On": "BOOL", "Axes": "ARRAY[1..2] OF Axis", "Names": "ARRAY[0..1] OF STRING[5]",
                      "Wide": "WSTRING[4]", "At": "DTL", "Speeds": "ARRAY[0..1, 0..1] OF REAL"}}}}}},
        "dbs": [{{"name": "Opt", "number": 1, "members": {members}}},
                {{"name": "Std", "number": 2, "optimized": false, "members": {members}}}]
    }}}}"#
    ));
    for db in ["Opt", "Std"] {
        for name in [
            "Unit.At",
            "Units[0].At",
            "Units[1].At",
            "Units[2].At",
            "Stamps[0]",
            "Stamps[1]",
        ] {
            sim.set_value(&format!("{db}.{name}"), &json!("2026-11-18T16:34:46"))
                .expect("a date");
        }
    }
    let d = open(&server);
    for db in ["Opt", "Std"] {
        for name in ["Unit", "Units[1]", "Loose"] {
            let tag = format!("{db}.{name}");
            let before = value(&d, &format!("{db}.Units"));
            let new = varied(&value(&d, &tag));
            let w = d.write(&[(tag.as_str(), new.clone())]).expect("write");
            assert!(w[0].is_ok(), "{tag}: {:?}", w[0].error);
            assert_eq!(value(&d, &tag), new, "{tag}");
            let (Value::Array(before), Value::Array(after)) =
                (before, value(&d, &format!("{db}.Units")))
            else {
                panic!("an array")
            };
            assert_eq!((&after[0], &after[2]), (&before[0], &before[2]), "{tag}");
        }
        assert_eq!(value(&d, &format!("{db}.Unit.Axes[2].Pos")), Value::Int(21));
        assert_eq!(value(&d, &format!("{db}.Loose.Bits[8]")), Value::Bool(true));
        // one element of an array of DTL
        let (tag, at) = (
            format!("{db}.Stamps[1]"),
            s("2027-03-04T05:06:07.000000008"),
        );
        let w = d.write(&[(tag.as_str(), at.clone())]).expect("write");
        assert!(w[0].is_ok(), "{tag}: {:?}", w[0].error);
        assert_eq!(value(&d, &tag), at);
    }
    // members missing, unknown or out of range: nothing is written, and the error names the member
    let Value::Struct(unit) = value(&d, "Std.Unit") else {
        panic!("a struct")
    };
    let mut short = unit.clone();
    short.shift_remove("At");
    let mut extra = unit.clone();
    extra.insert("Nope".into(), Value::Int(1));
    let mut long = unit.clone();
    long.insert("Names".into(), Value::Array(vec![s("ok"), s("too long")]));
    for (bad, why) in [
        (short, "member At is missing"),
        (extra, "no member Nope"),
        (long, "Std.Unit.Names[element 1]"),
    ] {
        let w = d.write(&[("Std.Unit", Value::Struct(bad))]).expect("write");
        let e = w[0].error.as_ref().expect("refused");
        assert_eq!(e.kind, ErrorKind::BadValue);
        assert!(e.message.contains(why), "{}", e.message);
    }
    assert_eq!(value(&d, "Std.Unit"), Value::Struct(unit.clone()));
    // the type changed in the PLC: browsed again, then written
    let version = d.tags_version();
    assert!(sim.change_type("Unit"));
    let new = varied(&Value::Struct(unit));
    let w = d.write(&[("Std.Unit", new.clone())]).expect("write");
    assert!(w[0].is_ok(), "{:?}", w[0].error);
    assert_eq!(d.tags_version(), version + 1);
    assert_eq!(value(&d, "Std.Unit"), new);
    d.close().expect("close");
}

#[test]
fn an_array_of_structures_in_a_standard_block_is_one_byte_range() {
    let (sim, server) = start(
        r#"{"s7plus": {
        "types": {"Axis": {"members": {"Pos": "INT", "Ready": "BOOL"}},
                  "Unit": {"members": {"Id": "INT", "Axes": "ARRAY[1..3] OF Axis"}}},
        "dbs": [{"name": "Std", "number": 4, "optimized": false, "members": {
            "Id": "INT", "Axes": "ARRAY[1..20] OF Axis", "Timers": "ARRAY[0..1] OF IEC_TIMER", "Units": "ARRAY[0..1] OF Unit"}}]
    }}"#,
    );
    sim.set_value("Std.Axes[20]", &json!({"Pos": -7, "Ready": true}))
        .expect("set");
    sim.set_value("Std.Units[1].Axes[3].Pos", &json!(33))
        .expect("set");
    let d = open(&server);
    sim.record(true);
    let tags = ["Std.Axes", "Std.Units[1].Axes", "Std.Axes[20]"];
    let r = d.read(&tags).expect("read");
    let sizes: Vec<u32> = requests(&sim, function::GET_MULTI_VARIABLES)
        .iter()
        .map(|p| item_count(p))
        .collect();
    assert_eq!(sizes, vec![4], "one item per tag and the timestamp");
    let Some(Value::Array(axes)) = &r[0].value else {
        panic!("Axes: {:?}", r[0].error)
    };
    assert_eq!(axes.len(), 20);
    assert_eq!(Some(&axes[19]), r[2].value.as_ref());
    let Value::Struct(last) = &axes[19] else {
        panic!("a struct")
    };
    assert_eq!(
        (&last["Pos"], &last["Ready"]),
        (&Value::Int(-7), &Value::Bool(true))
    );
    let Some(Value::Array(nested)) = &r[1].value else {
        panic!("Units[1].Axes: {:?}", r[1].error)
    };
    let Value::Struct(third) = &nested[2] else {
        panic!("a struct")
    };
    assert_eq!(third["Pos"], Value::Int(33));
    // a download is noticed by the timestamp: browsed again, then read
    let version = d.tags_version();
    sim.change_program();
    assert_eq!(value(&d, "Std.Axes"), Value::Array(axes.clone()));
    assert_eq!(d.tags_version(), version + 1);
    // an injected fault on the array hits its byte range
    sim.inject(S7PlusFault::ItemError {
        tag: "Std.Axes".into(),
        code: 0x8104_8800_0000_FF80,
    });
    let r = d.read(&["Std.Axes"]).expect("read");
    assert_eq!(r[0].error.as_ref().map(|e| e.kind), Some(ErrorKind::Device));
    d.close().expect("close");
}

#[test]
fn udt_names_and_block_comments_come_from_the_block_list() {
    let (_sim, server) = start(PROGRAM);
    let d = open(&server);
    let tags = d.tags();
    assert_eq!(
        tags["Plant"].description.as_deref(),
        Some("Pumps of line 1")
    );
    let types = d.data_types();
    assert!(types.contains_key("Part"), "{:?}", types.keys());
    let pump = types
        .values()
        .find(|t| t.members.contains_key("Inlet"))
        .expect("the Pump FB type");
    assert_eq!(pump.members["Last"].type_name, "Part");
    let info = d.get_tag_info("Plant.Parts[2]").expect("info");
    assert_eq!(info.type_name, "Part");
    assert_eq!(d.tags_version(), 1);
    d.close().expect("close");
}

#[test]
fn an_fb_instance_reads_as_a_structure_of_its_members() {
    let (sim, server) = start(PROGRAM);
    sim.set_value("Plant.Pump1.Inlet.Open", &json!(true))
        .expect("set");
    sim.set_value("Plant.Pump1.Inlet.Position", &json!(12.5))
        .expect("set");
    sim.set_value("Plant.Pump1.Speed", &json!(1450))
        .expect("set");
    sim.set_value("Plant.Pump1.Stamp", &json!("2026-11-18T16:34:46.1"))
        .expect("set");
    let d = open(&server);
    assert_eq!(value(&d, "Plant.Pump1.Speed"), Value::Int(1450));
    let r = d.read(&["Plant.Pump1"]).expect("read").remove(0);
    let Some(Value::Struct(pump)) = r.value else {
        panic!("Pump1: {:?} {:?}", r.value, r.error)
    };
    assert_eq!(
        pump.keys().collect::<Vec<_>>(),
        vec!["Speed", "Inlet", "Last", "Stamp"]
    );
    assert_eq!(pump["Speed"], Value::Int(1450));
    let Value::Struct(inlet) = &pump["Inlet"] else {
        panic!("a nested FB instance is a struct too")
    };
    assert_eq!(inlet["Open"], Value::Bool(true));
    assert_eq!(inlet["Position"], Value::Real(12.5));
    let Value::Struct(last) = &pump["Last"] else {
        panic!("a UDT member is a struct")
    };
    assert_eq!(last["Count"], Value::DInt(0));
    assert_eq!(pump["Stamp"], s("2026-11-18T16:34:46.100000000"));
    // a member that fails fails the instance, with the member named
    sim.inject(S7PlusFault::ItemError {
        tag: "Plant.Pump1.Inlet.Position".into(),
        code: 0x8104_8800_0000_FF80,
    });
    let r = d.read(&["Plant.Pump1"]).expect("read").remove(0);
    let e = r.error.expect("an error");
    assert!(
        e.message.contains("Plant.Pump1.Inlet.Position"),
        "{}",
        e.message
    );
    d.close().expect("close");
}

/// Line1's first member is an array, so `change_program` changes the CRC its elements carry.
const ARRAY_FIRST: &str = r#"{"s7plus": {
  "types": {"Recipe": {"members": {"Speed": "REAL", "Count": "DINT"}}},
  "dbs": [{"name": "Line1", "number": 5, "members": {
    "Items": "ARRAY[1..5] OF INT",
    "Recipe": "Recipe",
    "Recipes": "ARRAY[1..3] OF Recipe"}}]
}}"#;

#[test]
fn an_idle_driver_catches_a_program_change_on_elements_and_whole_structures() {
    let (sim, server) = start(ARRAY_FIRST);
    sim.set_value("Line1.Items[2]", &json!(22)).expect("set");
    sim.set_value("Line1.Recipe.Count", &json!(9)).expect("set");
    // nothing fails between the download and the driver's next request: each check must catch it alone
    let d = open(&server);
    let version = d.tags_version();
    sim.change_program();
    let w = d
        .write(&[("Line1.Items[2]", Value::Int(23))])
        .expect("write");
    assert!(
        w[0].is_ok(),
        "an element write is refused, browsed and sent again: {:?}",
        w[0].error
    );
    assert_eq!(d.tags_version(), version + 1);
    assert_eq!(sim.value("Line1.Items[2]").expect("v"), json!(23));

    let d = open(&server);
    sim.change_program();
    assert_eq!(value(&d, "Line1.Items[2]"), Value::Int(23));
    assert_eq!(d.tags_version(), version + 1, "the browse found the change");

    let d = open(&server);
    let version = d.tags_version();
    assert!(sim.change_type("Recipe"));
    sim.record(true);
    let r = d.read(&["Line1.Recipe", "Line1.Recipes"]).expect("read");
    assert!(r.iter().all(|r| r.error.is_none()), "{r:?}");
    match &r[0].value {
        Some(Value::Struct(members)) => assert_eq!(members.get("Count"), Some(&Value::DInt(9))),
        other => panic!("Line1.Recipe: {other:?}"),
    }
    assert_eq!(
        d.tags_version(),
        version + 1,
        "a whole structure of a changed type browses"
    );
    assert!(
        sim.take_received()
            .iter()
            .any(|p| function_of(p) == function::EXPLORE)
    );
}
