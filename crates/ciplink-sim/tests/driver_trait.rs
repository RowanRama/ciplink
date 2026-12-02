//! The driver traits: every session driver used through `&dyn Driver`, and the CIP drivers through one generic
//! function over `Cip`.
#![allow(clippy::unwrap_used)]

use ciplink::cip::{CipDriver, CipOptions};
use ciplink::logix::driver::{LogixDriver, LogixOptions};
use ciplink::modbus::{ModbusDriver, ModbusOptions};
use ciplink::opcua::{OpcUaDriver, OpcUaOptions};
use ciplink::s7::{S7Driver, S7Options};
use ciplink::s7plus::{S7PlusDriver, S7PlusOptions};
use ciplink::session::{ConnectionState, SessionOptions};
use ciplink::slc::driver::SlcDriver;
use ciplink::{Cip, Driver, Value};
use ciplink_sim::opcua::{OpcUaSim, OpcUaSimConfig};
use ciplink_sim::s7::S7Simulator;
use ciplink_sim::s7plus::S7PlusSimulator;
use ciplink_sim::{FileConfig, Framing, ModbusSim, Simulator, SlcConfig};
use std::time::Duration;

fn logix_sim() -> Simulator {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tools/sim/");
    Simulator::from_file(format!("{dir}example_controller.json")).unwrap()
}

fn slc_sim() -> Simulator {
    Simulator::new(SlcConfig {
        files: vec![FileConfig::new(7, "N", 10)],
        ..SlcConfig::default()
    })
    .unwrap()
}

/// Open, write, read back, stats and close, knowing only `Driver`.
fn round_trip(d: &dyn Driver, tag: &str, value: Value) {
    assert!(d.open().unwrap());
    assert!(d.connected());
    assert_eq!(d.connection_state(), ConnectionState::Connected);
    let written = d.write(&[(tag, value.clone())]).unwrap();
    assert!(written[0].error.is_none(), "{written:?}");
    let read = d.read_async(&[tag]).wait().unwrap();
    assert_eq!(read[0].value, Some(value), "{read:?}");
    assert!(d.stats().replies > 0);
    d.reset_stats();
    assert_eq!(d.stats().replies, 0);
    d.close().unwrap();
    assert!(!d.connected());
    assert_eq!(d.connection_state(), ConnectionState::Closed);
}

#[test]
fn every_session_driver_works_through_dyn_driver() {
    let logix_sim = logix_sim();
    let logix =
        LogixDriver::with_connector("192.0.2.1", LogixOptions::default(), logix_sim.connector())
            .unwrap();
    round_trip(&logix, "dint1", Value::DInt(7));

    let slc_sim = slc_sim();
    let slc = SlcDriver::with_connector(
        "192.0.2.1",
        SlcDriver::default_options(),
        slc_sim.connector(),
    )
    .unwrap();
    round_trip(&slc, "N7:0", Value::Int(7));

    let modbus_sim =
        ModbusSim::from_json(r#"{"kind": "modbus", "units": [{"unit": 1, "holding": 10}]}"#)
            .unwrap();
    let modbus = ModbusDriver::with_connector(
        "tcp://sim",
        ModbusOptions::default(),
        modbus_sim.connector(Framing::Mbap),
    )
    .unwrap();
    round_trip(&modbus, "hr6", Value::UInt(66));

    let s7_sim = S7PlusSimulator::from_json(
        r#"{"s7plus": {"name": "PLC_1", "dbs": [
            {"name": "Data", "number": 1, "members": {"Count": {"type": "DINT", "value": 5}}}]}}"#,
    )
    .unwrap();
    let server = s7_sim.serve("127.0.0.1:0").unwrap();
    let s7 = S7PlusDriver::with_session(
        &format!("127.0.0.1:{}", server.port()),
        S7PlusOptions::default(),
        SessionOptions::off(),
    )
    .unwrap();
    round_trip(&s7, "Data.Count", Value::DInt(9));

    let classic_sim =
        S7Simulator::from_json(r#"{"s7": {"dbs": [{"number": 1, "size": 16}]}}"#).unwrap();
    let classic_server = classic_sim.serve("127.0.0.1:0").unwrap();
    let classic = S7Driver::with_session(
        &format!("127.0.0.1:{}", classic_server.port()),
        S7Options::default(),
        SessionOptions::off(),
    )
    .unwrap();
    round_trip(&classic, "DB1.DBW2:INT", Value::Int(-3));

    let ua_config = OpcUaSimConfig::from_json(
        r#"{"opcua": {"variables": [{"name": "Line1.Count", "type": "Int32", "value": 5}]}}"#,
    )
    .unwrap();
    let ua_sim = OpcUaSim::serve(&ua_config, "127.0.0.1:0").unwrap();
    let ua = OpcUaDriver::with_session(
        &ua_sim.url(),
        OpcUaOptions::default(),
        SessionOptions::off(),
    )
    .unwrap();
    round_trip(&ua, &ua_sim.node_id("Line1.Count"), Value::DInt(9));
}

/// The settings (set while closed) and, once `open` ran, a service, knowing only `Cip`.
fn settings_and_identity<D: Cip>(d: &D, open: impl FnOnce(&D) -> bool) {
    d.set_connection_size(500).unwrap();
    assert_eq!(d.connection_size(), 500);
    d.set_socket_timeout(Some(Duration::from_secs(3))).unwrap();
    assert_eq!(d.socket_timeout(), Some(Duration::from_secs(3)));
    assert!(open(d));
    assert!(!d.identity_at("").unwrap().product_name.is_empty());
}

#[test]
fn the_cip_drivers_share_their_settings_and_services() {
    let sim = logix_sim();
    let cip =
        CipDriver::with_connector("192.0.2.1", CipOptions::default(), sim.connector()).unwrap();
    settings_and_identity(&cip, |d| d.open().unwrap());
    let logix =
        LogixDriver::with_connector("192.0.2.1", LogixOptions::default(), sim.connector()).unwrap();
    settings_and_identity(&logix, |d| d.open().unwrap());
    let sim = slc_sim();
    let slc = SlcDriver::with_connector("192.0.2.1", SlcDriver::default_options(), sim.connector())
        .unwrap();
    settings_and_identity(&slc, |d| d.open().unwrap());
}
