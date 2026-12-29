//! `LogixDriver::read_planned` against the simulator: the values and types of a plain read, the reads sent, and
//! what `together` guarantees.
#![allow(clippy::unwrap_used)]

use ciplink::cip::CipOptions;
use ciplink::logix::driver::{LogixDriver, LogixOptions};
use ciplink::prelude::*;
use ciplink::session::SessionOptions;
use ciplink::{ErrorKind, Value};
use ciplink_sim::{Fault, LogixConfig, MemberConfig, Simulator, TagConfig, TypeConfig};
use serde_json::json;

const READ_TAG: u8 = 0x4C;
const READ_TAG_FRAGMENTED: u8 = 0x52;

fn open(sim: &Simulator, options: LogixOptions) -> LogixDriver {
    let plc =
        LogixDriver::with_session("192.0.2.1", options, SessionOptions::off(), sim.connector())
            .unwrap();
    assert!(plc.open().unwrap());
    plc
}

fn example() -> Simulator {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tools/sim/");
    Simulator::from_file(format!("{dir}example_controller.json")).unwrap()
}

/// `Line` (two small members far apart in 2,000 bytes, and a small nested structure) and `Big` (6,000 bytes).
fn plant() -> Simulator {
    Simulator::new(plant_config(32)).unwrap()
}

/// The plant, a `Motor` having `flags` BOOLs.
fn plant_config(flags: u32) -> LogixConfig {
    LogixConfig::default()
        .with_type(TypeConfig::udt(
            "Motor",
            [
                MemberConfig::new("Speed", "REAL"),
                MemberConfig::new("Status", "DINT"),
                MemberConfig::array("Flags", "BOOL", flags),
            ],
        ))
        .with_type(TypeConfig::udt(
            "Line",
            [
                MemberConfig::new("First", "DINT"),
                MemberConfig::array("Fill", "DINT", 500),
                MemberConfig::new("Last", "DINT"),
                MemberConfig::new("Motor", "Motor"),
            ],
        ))
        .with_type(TypeConfig::udt(
            "Big",
            [
                MemberConfig::new("First", "DINT"),
                MemberConfig::array("Fill", "DINT", 1500),
                MemberConfig::new("Motor", "Motor"),
            ],
        ))
        .with_tag(TagConfig::new("Line1", "Line").value(json!({
            "First": 1, "Last": 2, "Motor": {"Speed": 1.5, "Status": 8, "Flags": [false, true]}
        })))
        .with_tag(TagConfig::new("Big1", "Big").value(json!({"First": 3, "Motor": {"Status": 4}})))
        .with_tag(TagConfig::new("Motors", "Motor").dims(&[4]))
}

/// The read services in the frames received: (plain, fragmented).
fn reads(sim: &Simulator) -> (usize, usize) {
    let frames = sim.take_received();
    let count = |service| -> usize {
        frames
            .iter()
            .flat_map(|f| services(f))
            .filter(|&s| s == service)
            .count()
    };
    (count(READ_TAG), count(READ_TAG_FRAGMENTED))
}

/// The CIP services of a connected frame, those in a multi-service packet one by one.
fn services(frame: &[u8]) -> Vec<u8> {
    if frame.len() < 47 || frame[..2] != [0x70, 0x00] {
        return Vec::new();
    }
    let message = &frame[46..];
    if message[0] != 0x0A {
        return vec![message[0]];
    }
    let u16_at = |at: usize| usize::from(u16::from_le_bytes([message[at], message[at + 1]]));
    (0..u16_at(6))
        .map(|i| message[6 + u16_at(8 + 2 * i)])
        .collect()
}

fn sent(
    sim: &Simulator,
    plc: &LogixDriver,
    tags: &[&str],
    together: &[&str],
) -> (Vec<ciplink::cip::TagResult>, (usize, usize)) {
    sim.record(true);
    let results = plc.read_planned(tags, together).unwrap();
    let counts = reads(sim);
    sim.record(false);
    (results, counts)
}

#[test]
fn a_planned_read_gives_what_a_plain_read_gives() {
    let sim = example();
    let plc = open(&sim, LogixOptions::default());
    let tags = [
        "nested.udt1.bool",
        "nested.udt1.dint",
        "nested.udt1.dint.3",
        "nested.udt1.int.15",
        "nested.udt1.sint.9",
        "nested.udt1.real",
        "NESTED.UDT1.LINT",
        "nested.udt_ary1[2].real",
        "nested.udt_ary1",
        "nested.udt_ary1[1]",
        "nested.udt2.bools[33]",
        "nested.udt2.bools",
        "nested.udt2.dints[4]",
        "nested.udt2.dints",
        "nested.str1",
        "nested.str_ary1[1]",
        "nested.str1.LEN",
        "nested.tmr.PRE",
        "nested.tmr.DN",
        "nested.udt4.b9",
        "nested.udt4.bb20",
        "nested.nope",
        "nested.udt3",
        "bits_udt.b",
        "bits_udt.b.1",
        "bits_udt.w.9",
        "bits_udt.dw",
        "bits_udt.lw.40",
        "bits_udt.w.16",
        "udt_ary[1].dint",
        "udt_ary[1].int",
        "real_ary[1]",
        "real_ary[3]",
        "dint_ary[2]{3}",
        "dint_2d[1,2]",
        "bool_ary[40]",
        "bool_ary[41]",
        "holder.V",
        "holder.Valves[1].Mode",
        "valve1",
        "valve1.Count",
        "proc1.Speed",
        "proc1.Run",
        "dint1",
        "dint1",
        "nope",
    ];
    let plain = plc.read(&tags).unwrap();
    assert_eq!(plc.read_planned(&tags, &[]).unwrap(), plain);
    assert_eq!(
        plc.read_planned(&tags, &[]).unwrap(),
        plain,
        "again, from the kept plan"
    );
    let forced = plc
        .read_planned(&tags, &["nested", "bits_udt", "udt_ary[1]", "proc1"])
        .unwrap();
    for (forced, plain) in forced.iter().zip(&plain) {
        if plain.error.is_some() {
            assert!(forced.error.is_some(), "{forced:?}"); // the messages differ
        } else if plain.tag == "nested.str1.LEN" {
            assert!(forced.error.is_some(), "a string's value has no members");
        } else {
            assert_eq!(forced, plain);
        }
    }
    // LEN is read on its own, it does not spoil the read of the structure
    let (_, counts) = sent(
        &sim,
        &plc,
        &["nested.str1.LEN", "nested.udt3.dint1", "nested.udt3.dint2"],
        &[],
    );
    assert_eq!(counts, (2, 0));
}

#[test]
fn the_cheaper_read_is_sent() {
    let sim = plant();
    let plc = open(&sim, LogixOptions::default());
    // 12 bytes for two reads
    let (_, counts) = sent(
        &sim,
        &plc,
        &["Line1.Motor.Speed", "Line1.Motor.Status"],
        &[],
    );
    assert_eq!(counts, (1, 0));
    // 2,000 bytes to save one read: not worth it, though it fits one packet
    let (_, counts) = sent(&sim, &plc, &["Line1.First", "Line1.Last"], &[]);
    assert_eq!(counts, (2, 0));
    let (got, counts) = sent(&sim, &plc, &["Line1.First", "Line1.Last"], &["Line1"]);
    assert_eq!(counts, (1, 0));
    assert_eq!(got[1].value, Some(Value::DInt(2)));
}

#[test]
fn the_connection_size_bounds_the_plan() {
    let sim = plant();
    let options = LogixOptions {
        cip: CipOptions {
            connection_size: 500,
            ..CipOptions::default()
        },
        ..LogixOptions::default()
    };
    let plc = open(&sim, options);
    let (got, counts) = sent(&sim, &plc, &["Line1.First", "Line1.Last"], &["Line1"]);
    assert_eq!(counts, (0, 0));
    for r in &got {
        let error = r.error.as_ref().unwrap();
        assert_eq!(error.kind, ErrorKind::BadRequest);
        assert!(error.message.contains("in one reply"), "{error}");
    }
}

#[test]
fn together_takes_bits_and_never_splits() {
    let sim = plant();
    let plc = open(&sim, LogixOptions::default());
    let tags = [
        "line1.motor.Status.3",
        "Line1.Motor.Flags[1]",
        "Line1.Motor.Speed",
    ];
    let (got, counts) = sent(&sim, &plc, &tags, &["Line1.Motor"]);
    assert_eq!(counts, (1, 0));
    assert_eq!(got, plc.read(&tags).unwrap());
    // a structure below one that is itself requested and takes several replies is read on its own
    let tags = ["Big1", "Big1.Motor.Status", "Big1.Motor.Speed"];
    let (got, counts) = sent(&sim, &plc, &tags, &["Big1.Motor"]);
    assert_eq!(counts.0, 1);
    assert!(counts.1 >= 2);
    assert_eq!(got, plc.read(&tags).unwrap());
    // what cannot come in one reply is an error, the other tags are read
    let tags = ["Big1.First", "Motors[1].Speed", "Line1.First", "Gone.A"];
    let got = plc
        .read_planned(&tags, &["Big1", "Motors", "Line1.First", "Gone"])
        .unwrap();
    for r in &got {
        assert!(r.error.is_some() && r.value.is_none(), "{r:?}");
    }
    assert_eq!(got[3].error.as_ref().unwrap().kind, ErrorKind::NotFound);
}

#[test]
fn together_never_splits_whatever_was_read_before() {
    let sim = plant();
    let plain = ["Big1", "Big1.Motor"];
    let tags = ["Big1", "Big1.Motor.Status", "Big1.Motor.Speed"];
    let plc = open(&sim, LogixOptions::default());
    let cold = sent(&sim, &plc, &tags, &["Big1.Motor"]);
    assert_eq!(cold.1.0, 1);

    // both calls ask the planner for `Big1` and `Big1.Motor`, only one of them needs the motor in one reply
    let plc = open(&sim, LogixOptions::default());
    let (_, counts) = sent(&sim, &plc, &plain, &[]);
    assert_eq!(counts.0, 0, "the motor comes out of the fragmented read");
    let warm = sent(&sim, &plc, &tags, &["Big1.Motor"]);
    assert_eq!(warm, cold);
    // nor does the plan for `together` replace the cheaper one
    let (_, counts) = sent(&sim, &plc, &plain, &[]);
    assert_eq!(counts.0, 0);
}

#[test]
fn a_structure_refused_whole_is_read_by_its_members_and_not_tried_again() {
    let sim = plant();
    let plc = open(&sim, LogixOptions::default());
    sim.inject(Fault::TagStatus {
        tag: "Line1.Motor".into(),
        status: 0x0F,
        ext: None,
    });
    let tags = ["Line1.Motor.Speed", "Line1.Motor.Status"];
    let plain = plc.read(&tags).unwrap();
    assert!(plain.iter().all(|r| r.error.is_none()));
    let (got, counts) = sent(&sim, &plc, &tags, &[]);
    assert_eq!((got, counts), (plain.clone(), (3, 0)));
    let (got, counts) = sent(&sim, &plc, &tags, &[]);
    assert_eq!((got, counts), (plain, (2, 0)));
    // `together` does not fall back
    let (got, counts) = sent(&sim, &plc, &tags, &["Line1.Motor"]);
    assert_eq!(counts, (1, 0));
    for r in &got {
        assert_eq!(r.error.as_ref().unwrap().kind, ErrorKind::Access, "{r:?}");
    }
}

#[test]
fn a_structure_that_outgrows_a_reply_in_a_download_is_not_torn() {
    let sim = plant();
    let plc = open(&sim, LogixOptions::default());
    let tags = ["Line1.Motor.Speed", "Line1.Motor.Status"];
    assert!(plc.read_planned(&tags, &["Line1.Motor"]).unwrap()[0].is_ok());
    sim.with_logix(|plc| plc.download(&plant_config(64_000)))
        .unwrap()
        .unwrap();
    // the plan was made before the download, the read finds the new tag table and loads it
    for _ in 0..2 {
        for r in plc.read_planned(&tags, &["Line1.Motor"]).unwrap() {
            let error = r.error.as_ref().unwrap();
            assert!(error.message.contains("in one reply"), "{error}");
        }
    }
    assert_eq!(
        plc.read_planned(&tags, &[]).unwrap(),
        plc.read(&tags).unwrap()
    );
}

#[test]
fn an_aoi_with_locals_is_not_read_together() {
    let sim = example();
    let plc = open(&sim, LogixOptions::default());
    let got = plc.read_planned(&["valve1.Mode"], &["valve1"]).unwrap();
    assert_eq!(got[0].error.as_ref().unwrap().kind, ErrorKind::Access);
    assert!(plc.read_planned(&["valve1.Mode"], &[]).unwrap()[0].is_ok());
}

#[test]
fn lazy_tags_are_planned_once_known() {
    let sim = plant();
    let options = LogixOptions {
        lazy_tags: true,
        ..LogixOptions::default()
    };
    let plc = open(&sim, options);
    let tags = ["Line1.Motor.Speed", "Line1.Motor.Status"];
    let first = plc.read_planned(&tags, &[]).unwrap();
    let (second, counts) = sent(&sim, &plc, &tags, &[]);
    assert_eq!(counts, (1, 0));
    assert_eq!(first, second);
    // `together` loads what it needs first
    let got = plc
        .read_planned(&["Motors[1].Speed"], &["Motors[1]"])
        .unwrap();
    assert!(got[0].is_ok(), "{got:?}");
}

#[test]
fn nothing_to_read() {
    let sim = plant();
    let plc = open(&sim, LogixOptions::default());
    assert!(plc.read_planned(&[], &["Line1"]).unwrap().is_empty());
}
