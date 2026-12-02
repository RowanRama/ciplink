//! An in-process MQTT broker (rumqttd) for the MQTT tests, with a local link that sees what a Sparkplug host
//! would and publishes its commands. Used by `src/mqtt_tests.rs` and `tests/mqtt_kill.rs`.
#![allow(clippy::unwrap_used, dead_code)]

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use prost::Message as _;
use rumqttd::local::LinkTx;
use rumqttd::{ConnectionSettings, Notification, RouterConfig, ServerSettings};

// the Sparkplug payload, as the including test file names it
use super::Payload;

/// A broker on a free port with a local link subscribed to `filter`.
pub struct Broker {
    pub port: u16,
    rx: Receiver<(String, Vec<u8>)>,
    link: LinkTx,
}

impl Broker {
    pub fn start(filter: &str) -> Broker {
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
            while let Ok(notification) = link_rx.recv() {
                if let Some(Notification::Forward(f)) = notification {
                    let topic = String::from_utf8_lossy(&f.publish.topic).into_owned();
                    if tx.send((topic, f.publish.payload.to_vec())).is_err() {
                        return;
                    }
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

    /// The next message (topic, payload); panics after 20 s.
    pub fn next_raw(&self) -> (String, Vec<u8>) {
        self.rx
            .recv_timeout(Duration::from_secs(20))
            .expect("no message")
    }

    /// The next Sparkplug message whose topic ends with `kind_device` (e.g. `DBIRTH/N/PLC1`), skipping others.
    pub fn next(&self, kind_device: &str) -> Payload {
        loop {
            let (topic, payload) = self.next_raw();
            if topic.ends_with(kind_device) {
                return Payload::decode(payload.as_slice()).unwrap();
            }
        }
    }

    pub fn publish(&mut self, topic: &str, payload: &Payload) {
        self.link
            .publish(topic.to_owned(), payload.encode_to_vec())
            .unwrap();
    }
}
