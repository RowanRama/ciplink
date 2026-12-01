//! A killed server (no MQTT DISCONNECT) is declared dead by the broker: the NDEATH will with the bdSeq of its
//! NBIRTH. Runs the real binary (`--mock`) against an in-process broker (rumqttd).
#![allow(clippy::unwrap_used)]

use std::process::{Command, Stdio};

use ciplink_server::sparkplug::{Payload, Value};

#[path = "support/broker.rs"]
mod broker;
use broker::Broker;

fn bd_seq(payload: &Payload) -> Option<Value> {
    payload
        .metrics
        .iter()
        .find(|m| m.name.as_deref() == Some("bdSeq"))
        .and_then(|m| m.value.clone())
}

#[test]
fn ndeath_will_when_the_server_is_killed() {
    let broker = Broker::start("spBv1.0/#");
    let port = broker.port;
    let dir = std::env::temp_dir().join(format!("ciplink-mqtt-kill-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("tags.json"),
        r#"{"Count": "DINT", "Speed": "REAL"}"#,
    )
    .unwrap();
    let config = format!(
        "[server]\nport = 0\naudit_log = \"\"\npages_file = \"\"\n\
         [plc.Line]\npath = \"192.0.2.1\"\nmock_tags = \"tags.json\"\n\
         [mqtt]\nbroker = \"mqtt://127.0.0.1:{port}\"\ngroup_id = \"Site\"\nedge_node_id = \"Edge1\"\n\
         tags = [\"Count\", \"Speed\"]\n"
    );
    let path = dir.join("tagserver.toml");
    std::fs::write(&path, config).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_ciplink-server"))
        .args(["run", "--mock", "--config"])
        .arg(&path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let nbirth = broker.next("spBv1.0/Site/NBIRTH/Edge1");
    assert_eq!(bd_seq(&nbirth), Some(Value::LongValue(0)));
    let dbirth = broker.next("spBv1.0/Site/DBIRTH/Edge1/Line");
    let names: Vec<_> = dbirth.metrics.iter().map(|m| m.name.clone()).collect();
    assert_eq!(names, [Some("Count".into()), Some("Speed".into())]);

    child.kill().unwrap();
    child.wait().unwrap();
    let ndeath = broker.next("spBv1.0/Site/NDEATH/Edge1");
    assert_eq!(bd_seq(&ndeath), Some(Value::LongValue(0)));
    assert_eq!(ndeath.seq, None);
    let _ = std::fs::remove_dir_all(&dir);
}
