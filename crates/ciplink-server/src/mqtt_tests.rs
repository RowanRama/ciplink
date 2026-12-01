//! The MQTT publisher against an in-process broker (rumqttd): a test link subscribed to `spBv1.0/#` sees what a
//! Sparkplug host would, and publishes the host's commands.
#![allow(clippy::unwrap_used)]

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use ciplink::Value as PlcValue;
use prost::Message as _;
use rumqttd::local::LinkTx;
use rumqttd::{ConnectionSettings, Notification, RouterConfig, ServerSettings};
use serde_json::json;

use crate::sparkplug::{DataType, Metric, Payload, REBIRTH, Value};
use crate::testing::{Make, TestServer, audit_lines, plant};

/// A broker on a free port with a local link subscribed to `filter`.
struct Broker {
    port: u16,
    rx: Receiver<(String, Vec<u8>)>,
    link: LinkTx,
}

impl Broker {
    fn start(filter: &str) -> Broker {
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
        link.subscribe(filter).unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            loop {
                match link_rx.recv() {
                    Ok(Some(Notification::Forward(f))) => {
                        let topic = String::from_utf8_lossy(&f.publish.topic).into_owned();
                        if tx.send((topic, f.publish.payload.to_vec())).is_err() {
                            return;
                        }
                    }
                    Ok(_) => {}
                    Err(_) => return,
                }
            }
        });
        // listening before a client connects (else its first attempt waits out the reconnect delay)
        let end = Instant::now() + Duration::from_secs(5);
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(Instant::now() < end, "the broker does not listen");
            std::thread::sleep(Duration::from_millis(10));
        }
        Broker { port, rx, link }
    }

    /// The next message (topic, payload); panics after 10 s.
    fn next_raw(&self) -> (String, Vec<u8>) {
        self.rx
            .recv_timeout(Duration::from_secs(10))
            .expect("no message")
    }

    /// The next message whose topic ends with `kind_device` (e.g. `DBIRTH/N/PLC1`), skipping others.
    fn next(&self, kind_device: &str) -> Payload {
        loop {
            let (topic, payload) = self.next_raw();
            if topic.ends_with(kind_device) {
                return Payload::decode(payload.as_slice()).unwrap();
            }
        }
    }

    fn publish(&mut self, topic: &str, payload: &Payload) {
        self.link
            .publish(topic.to_owned(), payload.encode_to_vec())
            .unwrap();
    }
}

fn server(broker: &Broker, extra: &str, plc_extra: &'static str) -> TestServer {
    let tail = format!(
        "[mqtt]\nbroker = \"mqtt://127.0.0.1:{}\"\ngroup_id = \"G\"\nedge_node_id = \"N\"\n\
         tags = [\"Speed\", \"Count\", \"Line1\", \"Name1\"]\n{extra}",
        broker.port
    );
    Make {
        tail: Box::leak(tail.into_boxed_str()),
        extra: plc_extra,
        ..Make::default()
    }
    .start(|f| plant(&mut f["PLC1"].lock()))
}

fn named<'a>(payload: &'a Payload, name: &str) -> &'a Metric {
    payload
        .metrics
        .iter()
        .find(|m| m.name.as_deref() == Some(name))
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn births_data_by_exception_and_death_of_a_plc() {
    let broker = Broker::start("spBv1.0/#");
    let server = server(&broker, "", "");
    let nbirth = broker.next("NBIRTH/N");
    assert_eq!(nbirth.seq, Some(0));
    assert_eq!(named(&nbirth, "bdSeq").value, Some(Value::LongValue(0)));
    assert_eq!(
        named(&nbirth, REBIRTH).value,
        Some(Value::BooleanValue(false))
    );

    let dbirth = broker.next("DBIRTH/N/PLC1");
    assert_eq!(dbirth.seq, Some(1));
    let names: Vec<_> = dbirth
        .metrics
        .iter()
        .map(|m| m.name.clone().unwrap())
        .collect();
    assert_eq!(names, ["Speed", "Count", "Line1", "Name1"]);
    let types: Vec<_> = dbirth.metrics.iter().map(|m| m.datatype.unwrap()).collect();
    let expected = [
        DataType::Float,
        DataType::Int32,
        DataType::String,
        DataType::String,
    ];
    assert_eq!(types, expected.map(|t| t as u32));
    let aliases: Vec<_> = dbirth.metrics.iter().map(|m| m.alias.unwrap()).collect();
    assert_eq!(aliases, [1, 2, 3, 4]);
    // the first read has every value (one PLC, one poll group)
    assert_eq!(named(&dbirth, "Speed").value, Some(Value::FloatValue(3.5)));
    assert_eq!(named(&dbirth, "Count").value, Some(Value::IntValue(9)));
    assert_eq!(
        named(&dbirth, "Name1").value,
        Some(Value::StringValue("hello".into()))
    );
    let Some(Value::StringValue(line)) = &named(&dbirth, "Line1").value else {
        panic!("Line1 is not JSON text");
    };
    let line: serde_json::Value = serde_json::from_str(line).unwrap();
    assert!(line.is_object(), "{line}");

    // a change: DDATA with only that metric, by alias
    server.fake().set("Count", PlcValue::DInt(-3));
    let ddata = broker.next("DDATA/N/PLC1");
    assert_eq!(ddata.seq, Some(2));
    assert_eq!(ddata.metrics.len(), 1);
    assert_eq!(ddata.metrics[0].name, None);
    assert_eq!(ddata.metrics[0].alias, Some(2));
    assert_eq!(ddata.metrics[0].value, Some(Value::IntValue(-3i32 as u32)));

    // the PLC goes: DDEATH; it comes back: DBIRTH again
    server.fake().fail = true;
    let ddeath = broker.next("DDEATH/N/PLC1");
    assert_eq!(ddeath.seq, Some(3));
    assert!(ddeath.metrics.is_empty());
    server.fake().fail = false;
    let dbirth = broker.next("DBIRTH/N/PLC1");
    assert_eq!(dbirth.seq, Some(4));
    assert_eq!(
        named(&dbirth, "Count").value,
        Some(Value::IntValue(-3i32 as u32))
    );

    // a clean stop publishes the NDEATH of the connection's bdSeq
    server.handle.stop().unwrap();
    let ndeath = broker.next("NDEATH/N");
    assert_eq!(ndeath.seq, None);
    assert_eq!(named(&ndeath, "bdSeq").value, Some(Value::LongValue(0)));
}

#[tokio::test(flavor = "multi_thread")]
async fn rebirth_on_node_control() {
    let mut broker = Broker::start("spBv1.0/#");
    let _server = server(&broker, "", "");
    broker.next("NBIRTH/N");
    broker.next("DBIRTH/N/PLC1");
    let ncmd = Payload {
        metrics: vec![Metric {
            name: Some(REBIRTH.into()),
            datatype: Some(DataType::Boolean as u32),
            value: Some(Value::BooleanValue(true)),
            ..Metric::default()
        }],
        ..Payload::default()
    };
    broker.publish("spBv1.0/G/NCMD/N", &ncmd);
    let nbirth = broker.next("NBIRTH/N");
    assert_eq!(nbirth.seq, Some(0));
    assert_eq!(named(&nbirth, "bdSeq").value, Some(Value::LongValue(0)));
    let dbirth = broker.next("DBIRTH/N/PLC1");
    assert_eq!((dbirth.seq, dbirth.metrics.len()), (Some(1), 4));
}

#[tokio::test(flavor = "multi_thread")]
async fn seq_wraps_from_255_to_0() {
    let broker = Broker::start("spBv1.0/#");
    let server = server(&broker, "", "");
    assert_eq!(broker.next("NBIRTH/N").seq, Some(0));
    assert_eq!(broker.next("DBIRTH/N/PLC1").seq, Some(1));
    // one change at a time, each its own DDATA: seq 2 ..= 255, then 0, 1
    for i in 0..256i32 {
        server.fake().set("Count", PlcValue::DInt(100 + i));
        let ddata = broker.next("DDATA/N/PLC1");
        assert_eq!(
            ddata.metrics[0].value,
            Some(Value::IntValue(100 + i as u32))
        );
        assert_eq!(ddata.seq, Some((2 + i as u64) % 256));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn dcmd_writes_go_through_the_token() {
    let mut broker = Broker::start("spBv1.0/#");
    let rule = "[[plc.PLC1.rule]]\nmatch = [\"Speed\", \"Count\"]\nwritable = true\n";
    let server = server(&broker, "write_token = \"hmi1\"\n", rule);
    broker.next("DBIRTH/N/PLC1");
    let dcmd = Payload {
        metrics: vec![
            // hmi1 may write PLC1/Speed* only
            Metric {
                alias: Some(2),
                value: Some(Value::IntValue(5)),
                ..Metric::default()
            },
            Metric {
                name: Some("Speed".into()),
                value: Some(Value::FloatValue(12.5)),
                ..Metric::default()
            },
        ],
        ..Payload::default()
    };
    broker.publish("spBv1.0/G/DCMD/N/PLC1", &dcmd);
    let lines = audit_lines(&server.audit_log(), 2);
    let line = |tag: &str| lines.iter().find(|l| l["tag"] == tag).unwrap().clone();
    assert_eq!(line("PLC1/Count")["kind"], "not_allowed");
    assert_eq!(line("PLC1/Speed")["ok"], true);
    assert_eq!(line("PLC1/Speed")["token"], "hmi1");
    assert_eq!(server.fake().written(), [("Speed".to_owned(), json!(12.5))]);
    // and the new value comes back as data
    let ddata = broker.next("DDATA/N/PLC1");
    assert_eq!(ddata.metrics[0].alias, Some(1));
    assert_eq!(ddata.metrics[0].value, Some(Value::FloatValue(12.5)));
}

#[tokio::test(flavor = "multi_thread")]
async fn json_mode_retains_a_topic_per_tag() {
    let broker = Broker::start("site/#");
    let tail = format!(
        "[mqtt]\nbroker = \"mqtt://127.0.0.1:{}\"\nmode = \"json\"\ntopic_prefix = \"site\"\n\
         tags = [\"Count\"]\nqos = 1\n",
        broker.port
    );
    let server = Make {
        tail: Box::leak(tail.into_boxed_str()),
        ..Make::default()
    }
    .start(|f| plant(&mut f["PLC1"].lock()));
    let mut seen: HashMap<String, Vec<u8>> = HashMap::new();
    while !seen.contains_key("site/PLC1/Count") || !seen.contains_key("site/status") {
        let (topic, payload) = broker.next_raw();
        seen.insert(topic, payload);
    }
    assert_eq!(seen["site/status"], b"online");
    let value: serde_json::Value = serde_json::from_slice(&seen["site/PLC1/Count"]).unwrap();
    assert_eq!(
        (&value["value"], &value["quality"]),
        (&json!(9), &json!("good"))
    );

    // retained: a client that subscribes later gets the value
    let options = rumqttc::MqttOptions::new("late", "127.0.0.1", broker.port);
    let (client, mut events) = rumqttc::AsyncClient::new(options, 10);
    client
        .subscribe("site/PLC1/#", rumqttc::QoS::AtLeastOnce)
        .await
        .unwrap();
    let retained = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let rumqttc::Event::Incoming(rumqttc::Incoming::Publish(p)) =
                events.poll().await.unwrap()
            {
                return p;
            }
        }
    })
    .await
    .unwrap();
    assert!(retained.retain);
    assert_eq!(retained.topic, "site/PLC1/Count");
    server.handle.stop().unwrap();
    loop {
        let (topic, payload) = broker.next_raw();
        if topic == "site/status" {
            assert_eq!(payload, b"offline");
            break;
        }
    }
}

#[test]
fn tls_options_take_the_ca_file() {
    let dir = crate::testing::TempDir::new();
    let ca = dir.path().join("ca.pem");
    let cert = rcgen::generate_simple_self_signed(vec!["broker.example".into()]).unwrap();
    std::fs::write(&ca, cert.cert.pem()).unwrap();
    let text = format!(
        "[plc.P]
path = \"x\"
[mqtt]
broker = \"mqtts://broker.example\"
ca_file = '{}'
         group_id = \"G\"
edge_node_id = \"N\"
tags = [\"A\"]
",
        ca.display()
    );
    let data: serde_json::Value = toml::from_str(&text).unwrap();
    let mut cfg = crate::config::parse_config(&data, std::path::Path::new("."))
        .unwrap()
        .mqtt
        .unwrap();
    let options = crate::mqtt::options(&cfg).unwrap();
    assert_eq!(
        options.broker_address(),
        ("broker.example".to_owned(), 8883)
    );
    assert!(matches!(options.transport(), rumqttc::Transport::Tls(_)));
    cfg.ca_file = Some(dir.path().join("missing.pem"));
    assert!(
        crate::mqtt::options(&cfg)
            .unwrap_err()
            .contains("missing.pem")
    );
}
