//! The OPC UA client driver (`ciplink::opcua::OpcUaDriver`) against the OPC UA simulator (an async-opcua server
//! on 127.0.0.1): read, write, browse, subscriptions, reconnect with session reactivation, identities and a
//! signed and encrypted security policy. Every node name is invented.

use ciplink::opcua::{OpcUaDriver, OpcUaOptions, SecurityMode, SecurityPolicy};
use ciplink::prelude::*;
use ciplink::session::{ConnectionEvent, ConnectionState, SessionOptions, SubscribeOptions};
use ciplink::{CommKind, ErrorKind, Value};
use ciplink_sim::opcua::{OpcUaSim, OpcUaSimConfig};
use serde_json::json;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

const CONFIG: &str = r#"{"opcua": {
  "users": {"operator": "secret"},
  "variables": [
    {"name": "Line1.Speed", "type": "Double", "value": 1.5},
    {"name": "Line1.Count", "type": "Int32", "value": -300},
    {"name": "Line1.Running", "type": "Boolean", "value": true},
    {"name": "Line1.Name", "type": "String", "value": "Mix1"},
    {"name": "Line1.Recipe", "type": "Int16", "value": [1, 2, 3]},
    {"name": "Line1.Locked", "type": "UInt16", "value": 7, "writable": false},
    {"name": "Types.SByte", "type": "SByte", "value": -5},
    {"name": "Types.Byte", "type": "Byte", "value": 200},
    {"name": "Types.UInt32", "type": "UInt32", "value": 4000000000},
    {"name": "Types.Int64", "type": "Int64", "value": -1234567890123},
    {"name": "Types.UInt64", "type": "UInt64", "value": 18000000000000000000},
    {"name": "Types.Float", "type": "Float", "value": 2.5},
    {"name": "Types.Stamp", "type": "DateTime", "value": "2026-11-18T16:34:46Z"},
    {"name": "Types.Raw", "type": "ByteString", "value": "00ab"},
    {"name": "Types.Any", "type": "Int32", "value": 5, "untyped": true}
  ]
}}"#;

fn sim() -> OpcUaSim {
    let config = OpcUaSimConfig::from_json(CONFIG).expect("config");
    OpcUaSim::serve(&config, "127.0.0.1:0").expect("serve")
}

fn options() -> OpcUaOptions {
    OpcUaOptions::default().with_timeout(Duration::from_secs(5))
}

fn fast_reconnect() -> SessionOptions {
    SessionOptions {
        reconnect_min: Duration::from_millis(50),
        reconnect_max: Duration::from_millis(200),
        ..SessionOptions::default()
    }
}

fn open(sim: &OpcUaSim) -> OpcUaDriver {
    let d =
        OpcUaDriver::with_session(&sim.url(), options(), SessionOptions::off()).expect("driver");
    assert!(d.open().expect("open"));
    d
}

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(20) {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for {what}");
}

fn read_one(d: &OpcUaDriver, node: &str) -> ciplink::cip::TagResult {
    d.read(&[node]).expect("read").remove(0)
}

#[test]
fn reads_every_type() {
    let sim = sim();
    let d = open(&sim);
    let ns = sim.namespace();
    let cases = [
        ("Line1.Speed", Value::LReal(1.5), "Double"),
        ("Line1.Count", Value::DInt(-300), "Int32"),
        ("Line1.Running", Value::Bool(true), "Boolean"),
        ("Line1.Name", Value::String("Mix1".into()), "String"),
        (
            "Line1.Recipe",
            Value::Array(vec![Value::Int(1), Value::Int(2), Value::Int(3)]),
            "Int16[3]",
        ),
        ("Line1.Locked", Value::UInt(7), "UInt16"),
        ("Types.SByte", Value::SInt(-5), "SByte"),
        ("Types.Byte", Value::USInt(200), "Byte"),
        ("Types.UInt32", Value::UDInt(4_000_000_000), "UInt32"),
        ("Types.Int64", Value::LInt(-1_234_567_890_123), "Int64"),
        (
            "Types.UInt64",
            Value::ULInt(18_000_000_000_000_000_000),
            "UInt64",
        ),
        ("Types.Float", Value::Real(2.5), "Float"),
        ("Types.Raw", Value::Bytes(vec![0, 0xab]), "ByteString"),
    ];
    let names: Vec<String> = cases
        .iter()
        .map(|(n, _, _)| format!("ns={ns};s={n}"))
        .collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let results = d.read(&refs).expect("read");
    for ((name, value, data_type), r) in cases.iter().zip(&results) {
        assert_eq!(r.error, None, "{name}");
        assert_eq!(r.value.as_ref(), Some(value), "{name}");
        assert_eq!(r.data_type.as_deref(), Some(*data_type), "{name}");
    }
    let stamp = read_one(&d, &sim.node_id("Types.Stamp"));
    let Some(Value::String(text)) = &stamp.value else {
        panic!("{stamp:?}")
    };
    assert!(text.starts_with("2026-11-18T16:34:46"), "{text}");
    // a standard node, and the namespace URI form
    let state = read_one(&d, "i=2259");
    assert_eq!(state.value, Some(Value::DInt(0)), "server state Running");
    let by_uri = read_one(&d, "nsu=urn:ciplink:sim;s=Line1.Speed");
    assert_eq!(by_uri.value, Some(Value::LReal(1.5)));
    d.close().expect("close");
}

#[test]
fn bad_node_ids_are_tag_errors() {
    let sim = sim();
    let d = open(&sim);
    let results = d
        .read(&[
            "ns=2;s=No.Such",
            "not a node id",
            "nsu=urn:nobody;s=x",
            &sim.node_id("Line1.Count"),
        ])
        .expect("read");
    let kinds: Vec<Option<ErrorKind>> = results
        .iter()
        .map(|r| r.error.as_ref().map(|e| e.kind))
        .collect();
    assert_eq!(
        kinds,
        [
            Some(ErrorKind::NotFound),
            Some(ErrorKind::BadRequest),
            Some(ErrorKind::NotFound),
            None
        ]
    );
    assert!(
        results[0]
            .error
            .as_ref()
            .is_some_and(|e| e.message.starts_with("BadNodeIdUnknown")),
        "{results:?}"
    );
}

#[test]
fn writes_convert_to_the_node_type() {
    let sim = sim();
    let d = open(&sim);
    let speed = sim.node_id("Line1.Speed");
    let count = sim.node_id("Line1.Count");
    let recipe = sim.node_id("Line1.Recipe");
    let name = sim.node_id("Line1.Name");
    let stamp = sim.node_id("Types.Stamp");
    let results = d
        .write(&[
            (speed.as_str(), Value::LInt(3)),
            (count.as_str(), Value::LInt(42)),
            (
                recipe.as_str(),
                Value::Array(vec![Value::LInt(4), Value::LInt(5), Value::LInt(6)]),
            ),
            (name.as_str(), Value::String("Mix2".into())),
            (stamp.as_str(), Value::String("2027-01-02T03:04:05Z".into())),
        ])
        .expect("write");
    assert!(results.iter().all(|r| r.error.is_none()), "{results:?}");
    assert_eq!(results[0].data_type.as_deref(), Some("Double"));
    assert_eq!(results[0].value, Some(Value::LInt(3)));
    assert_eq!(results[2].data_type.as_deref(), Some("Int16[3]"));
    assert_eq!(sim.value("Line1.Speed"), Ok(json!(3.0)));
    assert_eq!(sim.value("Line1.Count"), Ok(json!(42)));
    assert_eq!(sim.value("Line1.Recipe"), Ok(json!([4, 5, 6])));
    assert_eq!(sim.value("Line1.Name"), Ok(json!("Mix2")));
    assert!(sim.value("Types.Stamp").is_ok_and(|v| {
        v.as_str()
            .is_some_and(|s| s.starts_with("2027-01-02T03:04:05"))
    }));

    // out of range, wrong class, read only, unknown
    let locked = sim.node_id("Line1.Locked");
    let results = d
        .write(&[
            (count.as_str(), Value::LInt(1 << 40)),
            (name.as_str(), Value::LInt(1)),
            (locked.as_str(), Value::LInt(1)),
            ("ns=2;s=No.Such", Value::LInt(1)),
        ])
        .expect("write");
    let kinds: Vec<Option<ErrorKind>> = results
        .iter()
        .map(|r| r.error.as_ref().map(|e| e.kind))
        .collect();
    assert_eq!(
        kinds,
        [
            Some(ErrorKind::BadValue),
            Some(ErrorKind::BadValue),
            Some(ErrorKind::Access),
            Some(ErrorKind::NotFound)
        ]
    );
    assert_eq!(sim.value("Line1.Count"), Ok(json!(42)));

    // a variable declared BaseDataType takes its current value's type
    let any = sim.node_id("Types.Any");
    let r = d.write(&[(any.as_str(), Value::LInt(12))]).expect("write");
    assert_eq!(r[0].error, None, "{r:?}");
    assert_eq!(r[0].data_type.as_deref(), Some("Int32"));
    assert_eq!(sim.value("Types.Any"), Ok(json!(12)));
}

#[test]
fn requests_are_split_at_the_server_operation_limits() {
    let config = OpcUaSimConfig {
        max_nodes_per_read: Some(2),
        max_nodes_per_write: Some(2),
        ..OpcUaSimConfig::from_json(CONFIG).expect("config")
    };
    let sim = OpcUaSim::serve(&config, "127.0.0.1:0").expect("serve");
    let d = open(&sim);
    let names: Vec<String> = [
        "Line1.Speed",
        "Line1.Count",
        "Line1.Name",
        "Types.Byte",
        "Types.Float",
    ]
    .iter()
    .map(|n| sim.node_id(n))
    .collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let results = d.read(&refs).expect("read");
    assert!(results.iter().all(|r| r.value.is_some()), "{results:?}");
    let writes: Vec<(&str, Value)> = refs[..3]
        .iter()
        .zip([
            Value::LReal(2.0),
            Value::LInt(3),
            Value::String("Mix9".into()),
        ])
        .map(|(n, v)| (*n, v))
        .collect();
    let results = d.write(&writes).expect("write");
    assert!(results.iter().all(|r| r.error.is_none()), "{results:?}");
    assert_eq!(sim.value("Line1.Name"), Ok(json!("Mix9")));
}

#[test]
fn a_lost_reply_mid_write_keeps_the_confirmed_chunks() {
    let config = OpcUaSimConfig {
        max_nodes_per_write: Some(2),
        ..OpcUaSimConfig::from_json(CONFIG).expect("config")
    };
    let sim = OpcUaSim::serve(&config, "127.0.0.1:0").expect("serve");
    let d = OpcUaDriver::with_session(
        &sim.url(),
        OpcUaOptions::default().with_timeout(Duration::from_secs(1)),
        SessionOptions::off(),
    )
    .expect("driver");
    assert!(d.open().expect("open"));
    let names: Vec<String> = [
        "Line1.Speed",
        "Line1.Count",
        "Line1.Name",
        "Types.Byte",
        "Types.Float",
        "Types.SByte",
    ]
    .iter()
    .map(|n| sim.node_id(n))
    .collect();
    let values = [
        Value::LReal(7.5),
        Value::LInt(11),
        Value::String("Mix7".into()),
        Value::LInt(17),
        Value::LReal(4.5),
        Value::LInt(-9),
    ];
    let writes: Vec<(&str, Value)> = names.iter().map(String::as_str).zip(values).collect();
    // three requests of two: the server applies the second, its reply is lost
    sim.drop_replies_from_write(2);
    let r = d.write(&writes).expect("the confirmed writes come back");
    sim.drop_replies_from_write(0);
    assert_eq!(r.len(), 6);
    // confirmed by the server
    assert!(r[..2].iter().all(|t| t.error.is_none()), "{r:?}");
    // sent, no answer: ambiguous
    for t in &r[2..4] {
        let e = t.error.as_ref().expect("ambiguous");
        assert_eq!((e.kind, e.comm), (ErrorKind::Comm, Some(CommKind::Timeout)));
        assert!(e.message.contains("may have been applied"), "{}", e.message);
    }
    // never sent
    for t in &r[4..] {
        let e = t.error.as_ref().expect("not sent");
        assert_eq!(e.kind, ErrorKind::Comm);
        assert!(e.message.starts_with("not sent"), "{}", e.message);
    }
    // what the server holds: the first two chunks applied, the third untouched
    assert_eq!(sim.value("Line1.Speed"), Ok(json!(7.5)));
    assert_eq!(sim.value("Line1.Count"), Ok(json!(11)));
    assert_eq!(sim.value("Line1.Name"), Ok(json!("Mix7")));
    assert_eq!(sim.value("Types.Byte"), Ok(json!(17)));
    assert_eq!(sim.value("Types.Float"), Ok(json!(2.5)));
    assert_eq!(sim.value("Types.SByte"), Ok(json!(-5)));
}

#[test]
fn browse_lists_children_with_data_types() {
    let sim = sim();
    let d = open(&sim);
    let objects = d.browse("i=85").expect("browse objects");
    let line1 = objects
        .iter()
        .find(|n| n.browse_name == "Line1")
        .expect("Line1 folder");
    assert_eq!(line1.node_class, "Object");
    assert_eq!(line1.node_id, sim.node_id("Line1"));
    assert_eq!(line1.data_type, None);
    assert!(
        objects.iter().any(|n| n.node_id == "i=2253"),
        "the Server object"
    );

    let children = d.browse(&line1.node_id).expect("browse Line1");
    let types: Vec<(&str, Option<&str>)> = children
        .iter()
        .map(|n| (n.browse_name.as_str(), n.data_type.as_deref()))
        .collect();
    assert!(types.contains(&("Speed", Some("Double"))), "{types:?}");
    assert!(types.contains(&("Recipe", Some("Int16[]"))), "{types:?}");
    assert!(children.iter().all(|n| n.node_class == "Variable"));

    let e = d.browse("ns=2;s=No.Such").expect_err("unknown node");
    assert_eq!(e.carried_kind(), Some(ErrorKind::NotFound), "{e}");
}

#[test]
fn subscriptions_report_server_changes() {
    let sim = sim();
    let d = open(&sim);
    let speed = sim.node_id("Line1.Speed");
    let count = sim.node_id("Line1.Count");
    let sub = d
        .subscribe(
            &[speed.as_str(), count.as_str(), "ns=2;s=No.Such"],
            SubscribeOptions {
                interval: Duration::from_millis(50),
                deadband: Some(1.0),
            },
        )
        .expect("subscribe");
    // the first notifications carry every value; the unknown node is that tag's error
    let mut seen = std::collections::HashMap::new();
    wait_for("initial values", || {
        if let Some(changes) = sub.recv_timeout(Duration::from_millis(100)) {
            for r in changes.results {
                seen.insert(r.tag.clone(), r);
            }
        }
        seen.len() == 3
    });
    assert_eq!(seen[&speed].value, Some(Value::LReal(1.5)));
    assert_eq!(seen[&count].value, Some(Value::DInt(-300)));
    assert_eq!(
        seen["ns=2;s=No.Such"].error.as_ref().map(|e| e.kind),
        Some(ErrorKind::NotFound)
    );

    // below the deadband: nothing; above it: the change
    sim.set("Line1.Speed", &json!(1.6)).expect("set");
    sim.set("Line1.Count", &json!(7)).expect("set");
    let mut got = Vec::new();
    wait_for("the count change", || {
        if let Some(changes) = sub.recv_timeout(Duration::from_millis(100)) {
            got.extend(changes.results);
        }
        got.iter().any(|r| r.tag == count)
    });
    assert!(got.iter().all(|r| r.tag != speed), "{got:?}");
    assert_eq!(
        got.iter()
            .find(|r| r.tag == count)
            .and_then(|r| r.value.clone()),
        Some(Value::DInt(7))
    );
    sim.set("Line1.Speed", &json!(5.0)).expect("set");
    wait_for("the speed change", || {
        sub.recv_timeout(Duration::from_millis(100))
            .is_some_and(|c| c.results.iter().any(|r| r.value == Some(Value::LReal(5.0))))
    });

    // a callback instead of recv; unsubscribing stops it
    let (tx, rx) = std::sync::mpsc::channel();
    sub.on_changes(move |c| {
        let _ = tx.send(c.results);
    });
    sim.set("Line1.Count", &json!(8)).expect("set");
    let results = rx.recv_timeout(Duration::from_secs(10)).expect("callback");
    assert_eq!(results[0].value, Some(Value::DInt(8)));
    sub.close();
    assert!(sub.is_closed());
    d.close().expect("close");
}

#[test]
fn a_subscription_made_before_open_starts_at_open() {
    let sim = sim();
    let d =
        OpcUaDriver::with_session(&sim.url(), options(), SessionOptions::off()).expect("driver");
    let count = sim.node_id("Line1.Count");
    let sub = d
        .subscribe(
            &[count.as_str()],
            SubscribeOptions {
                interval: Duration::from_millis(50),
                deadband: None,
            },
        )
        .expect("subscribe");
    let first = sub
        .recv_timeout(Duration::from_secs(5))
        .expect("not connected");
    assert_eq!(
        first.results[0].error.as_ref().and_then(|e| e.comm),
        Some(CommKind::NotConnected)
    );
    assert!(d.open().expect("open"));
    wait_for("the value after open", || {
        sub.recv_timeout(Duration::from_millis(100))
            .is_some_and(|c| c.results[0].value == Some(Value::DInt(-300)))
    });
}

#[test]
fn a_lost_connection_reconnects_and_subscriptions_resume() {
    let sim = sim();
    let events = Arc::new(Mutex::new(Vec::new()));
    let d = OpcUaDriver::with_session(&sim.url(), options(), fast_reconnect()).expect("driver");
    let seen = Arc::clone(&events);
    d.set_connection_callback(Some(Box::new(move |e: &ConnectionEvent| {
        seen.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(e.clone());
    })));
    assert!(d.open().expect("open"));
    let count = sim.node_id("Line1.Count");
    let sub = d
        .subscribe(
            &[count.as_str()],
            SubscribeOptions {
                interval: Duration::from_millis(50),
                deadband: None,
            },
        )
        .expect("subscribe");
    wait_for("the first value", || {
        sub.recv_timeout(Duration::from_millis(100))
            .is_some_and(|c| c.results[0].value.is_some())
    });

    let events_now = || {
        events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    };
    sim.close_connections();
    // the subscription reports the loss
    wait_for("the loss on the subscription", || {
        sub.recv_timeout(Duration::from_millis(100))
            .is_some_and(|c| c.results[0].error.is_some())
    });
    // with no request made, the connection state follows the library: disconnected, then connected again
    wait_for("the disconnected event", || {
        events_now()
            .iter()
            .any(|e| matches!(e, ConnectionEvent::Disconnected { .. }))
    });
    wait_for("the connected event after it", || {
        let events = events_now();
        let lost = events
            .iter()
            .position(|e| matches!(e, ConnectionEvent::Disconnected { .. }));
        lost.is_some_and(|i| events[i..].contains(&ConnectionEvent::Connected))
    });
    // the library reconnects (reactivating the session); reads work again
    wait_for("a read after the reconnect", || {
        d.read(&[count.as_str()])
            .is_ok_and(|r| r[0].value == Some(Value::DInt(-300)))
    });
    assert_eq!(d.connection_state(), ConnectionState::Connected);
    assert!(d.connected());
    // the subscription is good again and reports new changes
    // every change after the reconnect arrives, also one the server answered a request of the lost connection
    // with (found again from the sequence numbers)
    for n in [11, 12, 13] {
        sim.set("Line1.Count", &json!(n)).expect("set");
        wait_for("the change after the reconnect", || {
            sub.recv_timeout(Duration::from_millis(100))
                .is_some_and(|c| c.results[0].value == Some(Value::DInt(n)))
        });
    }
    d.close().expect("close");
    let events = events_now();
    assert_eq!(
        events.first(),
        Some(&ConnectionEvent::Connected),
        "{events:?}"
    );
}

#[test]
fn the_connection_state_follows_the_library_reconnect_at_once() {
    let sim = sim();
    let session = SessionOptions {
        reconnect_min: Duration::from_millis(50),
        reconnect_max: Duration::from_secs(2),
        ..SessionOptions::default()
    };
    let d = OpcUaDriver::with_session(&sim.url(), options(), session).expect("driver");
    assert!(d.open().expect("open"));
    sim.refuse_connections(true);
    sim.close_connections();
    wait_for("reconnecting", || {
        d.connection_state() == ConnectionState::Reconnecting
    });
    // long enough for the session core's own backoff and the library's to drift apart
    wait_for("the backoff to grow", || {
        d.stats().state_duration >= Duration::from_secs(6)
    });
    sim.refuse_connections(false);
    wait_for("the library to reconnect", || d.connected());
    let up = Instant::now();
    wait_for("the session core to follow", || {
        d.connection_state() == ConnectionState::Connected
    });
    // not at the core's next backoff step, up to reconnect_max away
    assert!(
        up.elapsed() < Duration::from_millis(500),
        "{:?}",
        up.elapsed()
    );
    assert!(d.read(&[sim.node_id("Line1.Count").as_str()]).is_ok());
    d.close().expect("close");
}

#[test]
fn after_a_server_restart_subscriptions_are_made_again_with_their_new_ids() {
    let mut sim = sim();
    let d = OpcUaDriver::with_session(&sim.url(), options(), fast_reconnect()).expect("driver");
    assert!(d.open().expect("open"));
    let count = sim.node_id("Line1.Count");
    let speed = sim.node_id("Line1.Speed");
    let fast = SubscribeOptions {
        interval: Duration::from_millis(50),
        deadband: None,
    };
    // server ids 1 and 2
    let a = d
        .subscribe(&[count.as_str()], fast.clone())
        .expect("subscribe a");
    let b = d.subscribe(&[speed.as_str()], fast).expect("subscribe b");
    let value_on = |sub: &ciplink::session::Subscription, value: Value| {
        wait_for("a value", || {
            sub.recv_timeout(Duration::from_millis(100))
                .is_some_and(|c| c.results[0].value.as_ref() == Some(&value))
        });
    };
    value_on(&a, Value::DInt(-300));
    sim.set("Line1.Speed", &json!(2.5)).expect("set");
    value_on(&b, Value::LReal(2.5));
    // a closes; it is deleted on the server at the next request, after the restart
    a.close();
    sim.restart().expect("restart");
    // b is made again on the new server (and gets id 1, a's old id): the restarted server's value
    value_on(&b, Value::LReal(1.5));
    // the request deletes a: not b
    wait_for("a read", || d.read(&[count.as_str()]).is_ok());
    sim.set("Line1.Speed", &json!(7.0)).expect("set");
    value_on(&b, Value::LReal(7.0));
    // and b goes on reporting after the delete has surely run
    assert_eq!(read_one(&d, &speed).value, Some(Value::LReal(7.0)));
    sim.set("Line1.Speed", &json!(8.0)).expect("set");
    value_on(&b, Value::LReal(8.0));
}

#[test]
fn a_subscription_made_while_the_link_is_down_starts_when_it_is_up() {
    let sim = sim();
    let d = OpcUaDriver::with_session(&sim.url(), options(), fast_reconnect()).expect("driver");
    assert!(d.open().expect("open"));
    sim.refuse_connections(true);
    sim.close_connections();
    wait_for("the loss", || !d.connected());
    let count = sim.node_id("Line1.Count");
    let sub = d
        .subscribe(
            &[count.as_str()],
            SubscribeOptions {
                interval: Duration::from_millis(50),
                deadband: None,
            },
        )
        .expect("subscribe");
    let first = sub
        .recv_timeout(Duration::from_secs(5))
        .expect("not connected");
    assert!(first.results[0].error.is_some());
    sim.refuse_connections(false);
    wait_for("the value once reconnected", || {
        sub.recv_timeout(Duration::from_millis(100))
            .is_some_and(|c| c.results[0].value == Some(Value::DInt(-300)))
    });
    sim.set("Line1.Count", &json!(21)).expect("set");
    wait_for("a change", || {
        sub.recv_timeout(Duration::from_millis(100))
            .is_some_and(|c| c.results[0].value == Some(Value::DInt(21)))
    });
}

#[test]
fn without_reconnect_a_lost_connection_stays_closed() {
    let sim = sim();
    let d = open(&sim);
    sim.refuse_connections(true);
    sim.close_connections();
    wait_for("the driver to see the loss", || !d.connected());
    let e = d
        .read(&[sim.node_id("Line1.Count").as_str()])
        .expect_err("lost");
    assert!(e.comm_kind().is_some(), "{e}");
    wait_for("closed", || d.connection_state() == ConnectionState::Closed);
    // open again by hand
    sim.refuse_connections(false);
    assert!(d.open().expect("open again"));
    assert_eq!(
        read_one(&d, &sim.node_id("Line1.Count")).value,
        Some(Value::DInt(-300))
    );
}

#[test]
fn identities() {
    let sim = sim();
    let user = |name: &str, pass: &str| {
        OpcUaDriver::with_session(
            &sim.url(),
            options().with_user(Some(name.into()), Some(pass.into())),
            SessionOptions::off(),
        )
        .expect("driver")
    };
    let d = user("operator", "secret");
    assert!(d.open().expect("open as operator"));
    assert_eq!(
        read_one(&d, &sim.node_id("Line1.Count")).value,
        Some(Value::DInt(-300))
    );
    d.close().expect("close");
    let e = user("operator", "wrong").open().expect_err("bad password");
    assert!(e.comm_kind().is_some(), "{e}");

    let no_anonymous = OpcUaSimConfig {
        anonymous: false,
        ..OpcUaSimConfig::from_json(CONFIG).expect("config")
    };
    let strict = OpcUaSim::serve(&no_anonymous, "127.0.0.1:0").expect("serve");
    let anonymous =
        OpcUaDriver::with_session(&strict.url(), options(), SessionOptions::off()).expect("driver");
    assert!(anonymous.open().is_err());
}

#[test]
fn basic256sha256_signed_and_encrypted() {
    let sim = sim();
    let pki = std::env::temp_dir().join("ciplink-test-opcua-pki");
    for mode in [SecurityMode::Sign, SecurityMode::SignAndEncrypt] {
        let d = OpcUaDriver::with_session(
            &sim.url(),
            options()
                .with_security(SecurityPolicy::Basic256Sha256, mode)
                .with_pki_dir(Some(pki.clone()))
                .with_trust_server_certs(true)
                .with_user(Some("operator".into()), Some("secret".into())),
            SessionOptions::off(),
        )
        .expect("driver");
        assert!(d.open().expect("open"), "{mode:?}");
        let count = sim.node_id("Line1.Count");
        let r = d.write(&[(count.as_str(), Value::LInt(9))]).expect("write");
        assert_eq!(r[0].error, None);
        assert_eq!(read_one(&d, &count).value, Some(Value::DInt(9)));
        d.close().expect("close");
    }
    // a policy the server does not offer
    let d = OpcUaDriver::with_session(
        &sim.url(),
        options()
            .with_security(SecurityPolicy::Aes256Sha256RsaPss, SecurityMode::Sign)
            .with_pki_dir(Some(pki)),
        SessionOptions::off(),
    )
    .expect("driver");
    assert!(d.open().is_err());
}

#[test]
fn an_unknown_server_certificate_is_refused_until_trusted() {
    let sim = sim();
    let pki = std::env::temp_dir().join(format!("ciplink-test-opcua-trust-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&pki);
    let driver = || {
        OpcUaDriver::with_session(
            &sim.url(),
            options()
                .with_security(SecurityPolicy::Basic256Sha256, SecurityMode::SignAndEncrypt)
                .with_pki_dir(Some(pki.clone())),
            SessionOptions::off(),
        )
        .expect("driver")
    };
    // the default verifies: the simulator's certificate is unknown, so it is refused and kept in rejected/
    let e = driver().open().expect_err("an unknown certificate");
    assert_eq!(e.comm_kind(), Some(CommKind::Tls), "{e}");
    let rejected: Vec<_> = std::fs::read_dir(pki.join("rejected"))
        .expect("rejected/")
        .map(|f| f.expect("entry").path())
        .collect();
    assert_eq!(rejected.len(), 1, "{rejected:?}");
    // trusting it (moving it to trusted/) lets the client connect
    let name = rejected[0].file_name().expect("name");
    std::fs::rename(&rejected[0], pki.join("trusted").join(name)).expect("trust");
    let d = driver();
    assert!(d.open().expect("open after trust"));
    let count = sim.node_id("Line1.Count");
    assert_eq!(read_one(&d, &count).value, Some(Value::DInt(-300)));
    d.close().expect("close");
    let _ = std::fs::remove_dir_all(&pki);
}

#[test]
fn stats_count_the_requests() {
    let sim = sim();
    let d = open(&sim);
    d.reset_stats();
    let count = sim.node_id("Line1.Count");
    for _ in 0..3 {
        d.read(&[count.as_str()]).expect("read");
    }
    let stats = d.stats();
    assert_eq!(stats.state, ConnectionState::Connected);
    assert_eq!((stats.requests, stats.replies), (3, 3));
    assert!(stats.rtt_avg.is_some());
    assert_eq!(stats.errors, 0);
    assert!(
        d.to_string()
            .starts_with("OpcUaDriver(opc.tcp://127.0.0.1:")
    );
    // concurrent reads (merged by the session when they queue together)
    let handles: Vec<_> = (0..5).map(|_| d.read_async(&[count.as_str()])).collect();
    for h in handles {
        assert_eq!(h.wait().expect("read")[0].value, Some(Value::DInt(-300)));
    }
}

#[test]
fn a_certificate_without_its_key_is_refused() {
    let sim = sim();
    let d = OpcUaDriver::with_session(
        &sim.url(),
        options().with_certificate(Some("own/cert.der".into()), None),
        SessionOptions::off(),
    )
    .expect("driver");
    let e = d.open().expect_err("no key");
    assert!(e.to_string().contains("private_key_path"), "{e}");
}
