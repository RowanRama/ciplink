//! A killed server (no MQTT DISCONNECT) is declared dead by the broker: the NDEATH will with the bdSeq of its
//! NBIRTH. Runs the real binary (`--mock`) against an in-process broker (rumqttd).
#![allow(clippy::unwrap_used)]

use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use ciplink_server::sparkplug::{Payload, Value};
use prost::Message as _;
use rumqttd::{ConnectionSettings, Notification, RouterConfig, ServerSettings};

/// A broker on a free port; returns the port and the messages of `spBv1.0/#`.
fn broker() -> (u16, Receiver<(String, Vec<u8>)>) {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let settings = ServerSettings {
        name: "v4".into(),
        listen: ([127, 0, 0, 1], port).into(),
        tls: None,
        next_connection_delay_ms: 1,
        connections: ConnectionSettings {
            connection_timeout_ms: 5000,
            max_payload_size: 1 << 20,
            max_inflight_count: 100,
            auth: None,
            external_auth: None,
            dynamic_filters: true,
        },
    };
    let config = rumqttd::Config {
        router: RouterConfig {
            max_connections: 100,
            max_outgoing_packet_count: 1000,
            max_segment_size: 1 << 24,
            max_segment_count: 10,
            ..RouterConfig::default()
        },
        v4: Some(HashMap::from([("v4".to_owned(), settings)])),
        ..rumqttd::Config::default()
    };
    let mut broker = rumqttd::Broker::new(config);
    let (mut link, mut link_rx) = broker.link("test").unwrap();
    std::thread::spawn(move || {
        let _ = broker.start();
    });
    link.subscribe("spBv1.0/#").unwrap();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let _link = link;
        while let Ok(notification) = link_rx.recv() {
            if let Some(Notification::Forward(f)) = notification {
                let topic = String::from_utf8_lossy(&f.publish.topic).into_owned();
                if tx.send((topic, f.publish.payload.to_vec())).is_err() {
                    return;
                }
            }
        }
    });
    let end = Instant::now() + Duration::from_secs(5);
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(Instant::now() < end, "the broker does not listen");
        std::thread::sleep(Duration::from_millis(10));
    }
    (port, rx)
}

fn next(rx: &Receiver<(String, Vec<u8>)>, topic: &str) -> Payload {
    loop {
        let (t, payload) = rx
            .recv_timeout(Duration::from_secs(20))
            .unwrap_or_else(|_| panic!("no {topic}"));
        if t == topic {
            return Payload::decode(payload.as_slice()).unwrap();
        }
    }
}

fn bd_seq(payload: &Payload) -> Option<Value> {
    payload
        .metrics
        .iter()
        .find(|m| m.name.as_deref() == Some("bdSeq"))
        .and_then(|m| m.value.clone())
}

#[test]
fn ndeath_will_when_the_server_is_killed() {
    let (port, rx) = broker();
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

    let nbirth = next(&rx, "spBv1.0/Site/NBIRTH/Edge1");
    assert_eq!(bd_seq(&nbirth), Some(Value::LongValue(0)));
    let dbirth = next(&rx, "spBv1.0/Site/DBIRTH/Edge1/Line");
    let names: Vec<_> = dbirth.metrics.iter().map(|m| m.name.clone()).collect();
    assert_eq!(names, [Some("Count".into()), Some("Speed".into())]);

    child.kill().unwrap();
    child.wait().unwrap();
    let ndeath = next(&rx, "spBv1.0/Site/NDEATH/Edge1");
    assert_eq!(bd_seq(&ndeath), Some(Value::LongValue(0)));
    assert_eq!(ndeath.seq, None);
    let _ = std::fs::remove_dir_all(&dir);
}
