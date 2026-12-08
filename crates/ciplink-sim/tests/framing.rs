//! TCP is a byte stream: a reply may arrive a byte at a time, or several frames in one read. Both S7 drivers
//! run here through a proxy that hands the simulator's replies over in 1 to 3 byte pieces, or holds them until
//! the line is quiet and hands everything over in one write, and must read the same values as without it.
#![allow(clippy::unwrap_used)]

use std::io::{ErrorKind as IoKind, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

use ciplink::Value;
use ciplink::prelude::*;
use ciplink::s7::{S7Driver, S7Options};
use ciplink::s7plus::{S7PlusDriver, S7PlusOptions};
use ciplink::session::SessionOptions;
use ciplink_sim::s7::S7Simulator;
use ciplink_sim::s7plus::S7PlusSimulator;

#[derive(Clone, Copy)]
enum Mode {
    /// Pieces of 1 to 3 bytes, each its own write.
    Trickle,
    /// Everything that arrived until 20 ms without a byte, in one write.
    Bunch,
}

/// Forwards the client's bytes as they come and the server's bytes as `mode` says. Returns the port to connect to.
fn proxy(upstream: u16, mode: Mode) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for client in listener.incoming() {
            let Ok(client) = client else { return };
            let Ok(server) = TcpStream::connect(("127.0.0.1", upstream)) else {
                return;
            };
            client.set_nodelay(true).unwrap();
            server.set_nodelay(true).unwrap();
            let (mut c_in, mut s_out) = (client.try_clone().unwrap(), server.try_clone().unwrap());
            thread::spawn(move || {
                let _ = std::io::copy(&mut c_in, &mut s_out);
                let _ = s_out.shutdown(Shutdown::Write);
            });
            thread::spawn(move || replies(server, client, mode));
        }
    });
    port
}

fn replies(mut server: TcpStream, mut client: TcpStream, mode: Mode) {
    let mut buf = [0u8; 65536];
    let mut held = Vec::new();
    if matches!(mode, Mode::Bunch) {
        server
            .set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
    }
    let mut piece = 0usize;
    loop {
        match server.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => match mode {
                Mode::Trickle => {
                    let mut rest = &buf[..n];
                    while !rest.is_empty() {
                        piece += 1;
                        let k = (piece % 3 + 1).min(rest.len());
                        if client.write_all(&rest[..k]).is_err() {
                            return;
                        }
                        rest = &rest[k..];
                    }
                }
                Mode::Bunch => held.extend_from_slice(&buf[..n]),
            },
            Err(e) if matches!(e.kind(), IoKind::WouldBlock | IoKind::TimedOut) => {
                if !held.is_empty() && client.write_all(&std::mem::take(&mut held)).is_err() {
                    return;
                }
            }
            Err(_) => break,
        }
    }
    let _ = client.write_all(&held);
    let _ = client.shutdown(Shutdown::Write);
}

const S7PLUS: &str = r#"{"s7plus": {
  "name": "PLC_Line1",
  "types": {"Recipe": {"members": {"Speed": "REAL", "Count": "DINT", "Name": "STRING[10]"}}},
  "dbs": [{"name": "Line1", "number": 5, "members": {
    "Count": {"type": "DINT", "value": -300},
    "Big": "ARRAY[1..1500] OF UDINT",
    "Grid": "ARRAY[0..3, 0..2] OF DINT",
    "Recipes": "ARRAY[1..20] OF Recipe",
    "Label": {"type": "STRING[40]", "value": "framing"}}}]
}}"#;

const S7PLUS_TAGS: [&str; 6] = [
    "Line1.Count",
    "Line1.Big",
    "Line1.Grid",
    "Line1.Recipes",
    "Line1.Big[1500]",
    "Line1.Label",
];

fn s7plus_reads(port: u16) -> Vec<String> {
    let options = S7PlusOptions::default().with_socket_timeout(Some(Duration::from_secs(10)));
    let d =
        S7PlusDriver::with_session(&format!("127.0.0.1:{port}"), options, SessionOptions::off())
            .unwrap();
    assert!(d.open().unwrap());
    let w = d
        .write(&[("Line1.Big[1500]", Value::UDInt(4_000_000_000))])
        .unwrap();
    assert!(w[0].error.is_none(), "{:?}", w[0].error);
    let out = d
        .read(&S7PLUS_TAGS)
        .unwrap()
        .into_iter()
        .map(|r| {
            assert!(r.error.is_none(), "{}: {:?}", r.tag, r.error);
            format!("{:?}", r.value)
        })
        .collect();
    assert!(d.tag_list().unwrap().len() > 20);
    d.close().unwrap();
    out
}

#[test]
fn s7plus_reads_the_same_trickled_or_bunched() {
    let sim = S7PlusSimulator::from_json(S7PLUS).unwrap();
    let server = sim.serve("127.0.0.1:0").unwrap();
    let direct = s7plus_reads(server.port());
    for mode in [Mode::Trickle, Mode::Bunch] {
        assert_eq!(s7plus_reads(proxy(server.port(), mode)), direct);
    }
}

const S7: &str = r#"{"s7": {
  "pdu_size": 240,
  "dbs": [{"number": 1, "size": 4096, "data": {"0": "3fc00000", "4000": "12345678"}}]
}}"#;

fn s7_reads(port: u16) -> Vec<String> {
    let d = S7Driver::with_session(
        &format!("127.0.0.1:{port}"),
        S7Options::default(),
        SessionOptions::off(),
    )
    .unwrap();
    assert!(d.open().unwrap());
    let w = d.write(&[("DB1.DBW100:INT", Value::Int(-7))]).unwrap();
    assert!(w[0].error.is_none(), "{:?}", w[0].error);
    let tags = [
        "DB1.DBD0:REAL",
        "DB1.DBB0:BYTE{4096}",
        "DB1.DBD4000:DWORD",
        "DB1.DBW100:INT",
    ];
    let out = d
        .read(&tags)
        .unwrap()
        .into_iter()
        .map(|r| {
            assert!(r.error.is_none(), "{}: {:?}", r.tag, r.error);
            format!("{:?}", r.value)
        })
        .collect();
    d.close().unwrap();
    out
}

#[test]
fn s7_reads_the_same_trickled_or_bunched() {
    let sim = S7Simulator::from_json(S7).unwrap();
    let server = sim.serve("127.0.0.1:0").unwrap();
    let direct = s7_reads(server.port());
    for mode in [Mode::Trickle, Mode::Bunch] {
        assert_eq!(s7_reads(proxy(server.port(), mode)), direct);
    }
}
