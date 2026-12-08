//! A simulated classic S7 CPU (an S7-300 / S7-400, or an S7-1200 / S7-1500 with PUT/GET enabled) speaking S7comm
//! over ISO-on-TCP, for testing S7 clients without hardware. Its codec is its own, written from the protocol notes
//! (`docs/dev/s7comm-driver.md`), not shared with the driver, so the driver's tests are differential. Every name in
//! it is invented.
//!
//! On a TCP connection it answers:
//!
//! - the COTP connection request with a CC (or a DR when [`S7Fault::RefuseConnections`] is set; a called TSAP
//!   other than the configured `remote_tsap` closes the connection without a reply, as an S7-1500 resets it),
//!   confirming the TPDU size asked for up to its own `tpdu`;
//! - setup communication, negotiating the smaller PDU size and AmQ of the request and its config;
//! - Read Var and Write Var of the I, Q, M, DB, timer and counter areas, with bit, byte (and the other
//!   elementary transport sizes), timer and counter items; item return codes 0x05 (out of range), 0x06 (transport
//!   size not valid for the area), 0x07 (write data length not the item's), 0x0A (no such area or DB);
//! - Read SZL 0x0111 (indexes 1, 6, 7) and 0x011C (indexes 1, 2, 3, 5, 7), one record each (or an error for
//!   every one with `read_szl` false).
//!
//! Requests (or replies) longer than the negotiated PDU size are answered with error class 0x85 code 0x00 in the
//! header (the simulator's choice; see the notes), and with `put_get` false Read / Write Var with 0x81 0x04. A
//! malformed frame or PDU closes the connection without a reply.
//!
//! ```no_run
//! use ciplink_sim::s7::S7Simulator;
//!
//! let sim = S7Simulator::from_json(r#"{"s7": {"dbs": [{"number": 1, "size": 16, "data": {"0": "3fc00000"}}]}}"#)
//!     .expect("config");
//! let server = sim.serve("127.0.0.1:0").expect("bind");
//! println!("S7 on {}", server.addr());
//! ```

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::ConfigError;

// ------------------------------------------------------------------------------------------------ config

/// The bytes of an area: its size and initial data.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AreaConfig {
    /// Size in bytes.
    pub size: u32,
    /// Initial bytes by start offset (decimal, as a JSON key), as hex: `{"0": "3fc00000", "10": "0102"}`.
    pub data: IndexMap<String, String>,
}

impl AreaConfig {
    /// An area of `size` zero bytes.
    pub fn new(size: u32) -> Self {
        AreaConfig {
            size,
            data: IndexMap::new(),
        }
    }
}

/// A data block.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DbConfig {
    /// DB number.
    pub number: u16,
    /// Size in bytes.
    pub size: u32,
    /// Initial bytes by start offset, as [`AreaConfig::data`].
    pub data: IndexMap<String, String>,
}

/// A classic S7 CPU: identity, limits and memory.
///
/// JSON form (the top-level key `"s7"` picks this device in the `ciplink-sim` binary):
///
/// ```json
/// {"s7": {
///   "pdu_size": 480, "order_number": "6ES7 000-0SIM0-0AB0", "firmware": [3, 2, 6],
///   "markers": {"size": 256, "data": {"10": "0007"}},
///   "dbs": [{"number": 1, "size": 64, "data": {"0": "3fc00000"}}]
/// }}
/// ```
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct S7SimConfig {
    /// Largest PDU it negotiates. Default 480.
    pub pdu_size: u16,
    /// Largest TPDU it confirms (128 to 1024; 2^n). Default 1024.
    pub tpdu: u16,
    /// Largest AmQ it negotiates. Default 3.
    pub max_amq: u16,
    /// The only called TSAP it accepts (a connection to any other is closed without a reply, as an S7-1500 resets
    /// it); None accepts any.
    pub remote_tsap: Option<u16>,
    /// Read Var and Write Var allowed; false answers them with error 0x8104, as a CPU without PUT/GET. Default
    /// true.
    pub put_get: bool,
    /// Read SZL served; false answers every Read SZL with an error (return code 0x0A), as a LOGO! or an S7-200
    /// may. Default true.
    pub read_szl: bool,
    /// Order number (SZL 0x0111 index 1), at most 20 characters.
    pub order_number: String,
    /// Firmware major, minor, patch (SZL 0x0111 index 7).
    pub firmware: [u8; 3],
    /// Module type name (SZL 0x011C index 7).
    pub module_type: String,
    /// Module name (SZL 0x011C index 2).
    pub module_name: String,
    /// Station name (SZL 0x011C index 1).
    pub station_name: String,
    /// Plant designation (SZL 0x011C index 3).
    pub plant: String,
    /// Serial number (SZL 0x011C index 5).
    pub serial_number: String,
    /// Inputs (I). Default 128 bytes.
    pub inputs: AreaConfig,
    /// Outputs (Q). Default 128 bytes.
    pub outputs: AreaConfig,
    /// Bit memory (M). Default 256 bytes.
    pub markers: AreaConfig,
    /// Number of timers. Default 64.
    pub timers: u16,
    /// Number of counters. Default 64.
    pub counters: u16,
    /// Data blocks.
    pub dbs: Vec<DbConfig>,
}

impl Default for S7SimConfig {
    fn default() -> Self {
        S7SimConfig {
            pdu_size: 480,
            tpdu: 1024,
            max_amq: 3,
            remote_tsap: None,
            put_get: true,
            read_szl: true,
            order_number: "6ES7 000-0SIM0-0AB0".to_owned(),
            firmware: [3, 2, 6],
            module_type: "CPU SIM-2 PN/DP".to_owned(),
            module_name: "SIM_CPU".to_owned(),
            station_name: "SIM_STATION".to_owned(),
            plant: String::new(),
            serial_number: "S C-SIM000000001".to_owned(),
            inputs: AreaConfig::new(128),
            outputs: AreaConfig::new(128),
            markers: AreaConfig::new(256),
            timers: 64,
            counters: 64,
            dbs: Vec::new(),
        }
    }
}

impl S7SimConfig {
    /// The config of a JSON document `{"s7": {...}}` (or the inner object alone).
    pub fn from_json(text: &str) -> Result<Self, ConfigError> {
        let json: Json = serde_json::from_str(text)
            .map_err(|e| ConfigError::new(format!("invalid JSON: {e}")))?;
        let inner = json.get("s7").cloned().unwrap_or(json);
        serde_json::from_value(inner).map_err(|e| ConfigError::new(format!("s7 config: {e}")))
    }
}

/// A memory area of the simulator.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum S7Area {
    /// Inputs.
    Input,
    /// Outputs.
    Output,
    /// Bit memory.
    Marker,
    /// A data block by number.
    Db(u16),
    /// Timers (2 bytes each).
    Timer,
    /// Counters (2 bytes each).
    Counter,
}

impl S7Area {
    /// `"I"`, `"Q"`, `"M"`, `"T"`, `"C"`, or `"DB"` with `db`.
    pub fn parse(name: &str, db: u16) -> Option<S7Area> {
        Some(match name.to_ascii_uppercase().as_str() {
            "I" | "E" => S7Area::Input,
            "Q" | "A" => S7Area::Output,
            "M" => S7Area::Marker,
            "DB" => S7Area::Db(db),
            "T" => S7Area::Timer,
            "C" | "Z" => S7Area::Counter,
            _ => return None,
        })
    }

    /// The area of an item's area code and DB number.
    fn of_wire(code: u8, db: u16) -> Option<S7Area> {
        Some(match code {
            0x81 => S7Area::Input,
            0x82 => S7Area::Output,
            0x83 => S7Area::Marker,
            0x84 => S7Area::Db(db),
            0x1D => S7Area::Timer,
            0x1C => S7Area::Counter,
            _ => return None,
        })
    }
}

/// A fault injected into an [`S7Simulator`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum S7Fault {
    /// Every reply is sent this late.
    Delay(Duration),
    /// The replies to the next `n` requests are not sent (the connection stays open).
    DropReplies(u32),
    /// Every connection open now is closed at once. New connections are served as usual.
    CloseConnections,
    /// New connections are refused with a COTP DR.
    RefuseConnections,
    /// Read and write items of this area fail with this return code.
    ItemError {
        /// The area (a DB by number).
        area: S7Area,
        /// The item return code, e.g. 0x03 (access not allowed).
        code: u8,
    },
    /// Read Var and Write Var are answered with this error class and code in the header.
    HeaderError {
        /// Error class.
        class: u8,
        /// Error code.
        code: u8,
    },
}

#[derive(Debug, Default)]
struct Faults {
    delay: Duration,
    drop_replies: u32,
    refuse: bool,
    items: Vec<(S7Area, u8)>,
    header: Option<u16>,
}

// ------------------------------------------------------------------------------------------------ device

struct Device {
    config: S7SimConfig,
    memory: HashMap<S7Area, Vec<u8>>,
    faults: Faults,
    requests: u64,
    recording: bool,
    log: Vec<Vec<u8>>,
}

fn hex(text: &str) -> Option<Vec<u8>> {
    let text: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
        .collect()
}

fn area_bytes(
    what: &str,
    size: u32,
    data: &IndexMap<String, String>,
) -> Result<Vec<u8>, ConfigError> {
    let mut bytes = vec![0u8; size as usize];
    for (offset, text) in data {
        let at: usize = offset
            .parse()
            .map_err(|_| ConfigError::new(format!("{what}: offset {offset:?} is not a number")))?;
        let value =
            hex(text).ok_or_else(|| ConfigError::new(format!("{what}: {text:?} is not hex")))?;
        bytes
            .get_mut(at..at + value.len())
            .ok_or_else(|| ConfigError::new(format!("{what}: data at {at} runs past its size")))?
            .copy_from_slice(&value);
    }
    Ok(bytes)
}

impl Device {
    fn new(config: S7SimConfig) -> Result<Self, ConfigError> {
        let mut memory = HashMap::new();
        memory.insert(
            S7Area::Input,
            area_bytes("inputs", config.inputs.size, &config.inputs.data)?,
        );
        memory.insert(
            S7Area::Output,
            area_bytes("outputs", config.outputs.size, &config.outputs.data)?,
        );
        memory.insert(
            S7Area::Marker,
            area_bytes("markers", config.markers.size, &config.markers.data)?,
        );
        memory.insert(S7Area::Timer, vec![0; usize::from(config.timers) * 2]);
        memory.insert(S7Area::Counter, vec![0; usize::from(config.counters) * 2]);
        for db in &config.dbs {
            if db.number == 0 || memory.contains_key(&S7Area::Db(db.number)) {
                return Err(ConfigError::new(format!(
                    "DB {} is zero or listed twice",
                    db.number
                )));
            }
            memory.insert(
                S7Area::Db(db.number),
                area_bytes(&format!("DB{}", db.number), db.size, &db.data)?,
            );
        }
        if !(64..=65535).contains(&config.pdu_size) {
            return Err(ConfigError::new("pdu_size is 64 to 65535"));
        }
        Ok(Device {
            config,
            memory,
            faults: Faults::default(),
            requests: 0,
            recording: false,
            log: Vec::new(),
        })
    }
}

/// One connection's state.
struct Conn {
    pdu: Option<u16>,
    tpdu: usize,
}

/// What to do with one request.
struct Outcome {
    reply: Option<Vec<u8>>,
    close: bool,
    delay: Duration,
}

const OK: u8 = 0xFF;

fn s7_pdu(
    rosctr: u8,
    reference: [u8; 2],
    error: Option<u16>,
    param: &[u8],
    data: &[u8],
) -> Vec<u8> {
    let mut out = vec![0x32, rosctr, 0, 0, reference[0], reference[1]];
    out.extend_from_slice(&(param.len() as u16).to_be_bytes());
    out.extend_from_slice(&(data.len() as u16).to_be_bytes());
    if let Some(e) = error {
        out.extend_from_slice(&e.to_be_bytes());
    }
    out.extend_from_slice(param);
    out.extend_from_slice(data);
    out
}

/// One parsed S7ANY item of a request.
struct ItemSpec {
    transport: u8,
    count: u16,
    db: u16,
    area: u8,
    address: u32,
}

fn parse_items(param: &[u8]) -> Option<Vec<ItemSpec>> {
    let n = usize::from(*param.get(1)?);
    let mut items = Vec::with_capacity(n);
    let mut at = 2;
    for _ in 0..n {
        let spec = param.get(at..at + 12)?;
        if spec[0] != 0x12 || spec[1] != 0x0A || spec[2] != 0x10 {
            return None;
        }
        items.push(ItemSpec {
            transport: spec[3],
            count: u16::from_be_bytes([spec[4], spec[5]]),
            db: u16::from_be_bytes([spec[6], spec[7]]),
            area: spec[8],
            address: u32::from_be_bytes([0, spec[9], spec[10], spec[11]]),
        });
        at += 12;
    }
    (at == param.len()).then_some(items)
}

/// Where an item's data lives: (area, first byte, byte count, bit) or an item return code.
fn locate(device: &Device, item: &ItemSpec) -> Result<(S7Area, usize, usize, Option<u8>), u8> {
    let area = S7Area::of_wire(item.area, item.db).ok_or(0x0A)?;
    if let Some((_, code)) = device.faults.items.iter().find(|(a, _)| *a == area) {
        return Err(*code);
    }
    let memory = device.memory.get(&area).ok_or(0x0A)?;
    let timer_like = matches!(area, S7Area::Timer | S7Area::Counter);
    let (start, len, bit) = match item.transport {
        0x1C | 0x1D if timer_like => {
            let ok = (item.transport == 0x1D) == (area == S7Area::Timer);
            if !ok {
                return Err(0x06);
            }
            (item.address as usize * 2, usize::from(item.count) * 2, None)
        }
        _ if timer_like => return Err(0x06),
        0x01 => {
            if item.count != 1 {
                return Err(0x06);
            }
            (
                (item.address >> 3) as usize,
                1,
                Some((item.address & 7) as u8),
            )
        }
        ts @ 0x02..=0x08 => {
            if item.address & 7 != 0 {
                return Err(0x05);
            }
            let size = match ts {
                0x02 | 0x03 => 1,
                0x04 | 0x05 => 2,
                _ => 4,
            };
            (
                (item.address >> 3) as usize,
                usize::from(item.count) * size,
                None,
            )
        }
        _ => return Err(0x06),
    };
    if start + len > memory.len() || len == 0 {
        return Err(0x05);
    }
    Ok((area, start, len, bit))
}

impl Device {
    /// Handles one request PDU.
    fn handle(&mut self, conn: &mut Conn, request: &[u8]) -> Outcome {
        self.requests += 1;
        if self.recording {
            self.log.push(request.to_vec());
        }
        let delay = self.faults.delay;
        let drop = self.faults.drop_replies > 0;
        if drop {
            self.faults.drop_replies -= 1;
        }
        let reply = self.reply(conn, request);
        Outcome {
            close: reply.is_none(),
            reply: if drop { None } else { reply },
            delay,
        }
    }

    /// The reply to a request; None closes the connection.
    fn reply(&mut self, conn: &mut Conn, request: &[u8]) -> Option<Vec<u8>> {
        if request.len() < 10 || request[0] != 0x32 || request[2..4] != [0, 0] {
            return None;
        }
        let plen = usize::from(u16::from_be_bytes([request[6], request[7]]));
        let dlen = usize::from(u16::from_be_bytes([request[8], request[9]]));
        if request.len() != 10 + plen + dlen {
            return None;
        }
        let reference = [request[4], request[5]];
        let param = &request[10..10 + plen];
        let data = &request[10 + plen..];
        let rosctr = request[1];
        if rosctr == 0x01 && param.first() == Some(&0xF0) {
            return self.setup(conn, reference, param);
        }
        let pdu = usize::from(conn.pdu?);
        let too_long = || Some(s7_pdu(0x02, reference, Some(0x8500), &[], &[]));
        if request.len() > pdu {
            return too_long();
        }
        let reply = match (rosctr, param.first()) {
            (0x01, Some(0x04 | 0x05)) => {
                if !self.config.put_get {
                    return Some(s7_pdu(0x02, reference, Some(0x8104), &[], &[]));
                }
                if let Some(error) = self.faults.header {
                    return Some(s7_pdu(0x02, reference, Some(error), &[], &[]));
                }
                let items = parse_items(param)?;
                if param[0] == 0x04 {
                    if !data.is_empty() {
                        return None;
                    }
                    self.read(reference, &items)
                } else {
                    self.write(reference, &items, data)?
                }
            }
            (0x07, _) => self.userdata(reference, param, data)?,
            _ => return None,
        };
        if reply.len() > pdu {
            return too_long();
        }
        Some(reply)
    }

    fn setup(&mut self, conn: &mut Conn, reference: [u8; 2], param: &[u8]) -> Option<Vec<u8>> {
        let [_, _, a0, a1, b0, b1, p0, p1] = param else {
            return None;
        };
        let max = self.config.max_amq.max(1);
        let calling = u16::from_be_bytes([*a0, *a1]).clamp(1, max);
        let called = u16::from_be_bytes([*b0, *b1]).clamp(1, max);
        let pdu = u16::from_be_bytes([*p0, *p1]).min(self.config.pdu_size);
        if pdu < 64 {
            return None;
        }
        conn.pdu = Some(pdu);
        let mut reply = vec![0xF0, 0x00];
        reply.extend_from_slice(&calling.to_be_bytes());
        reply.extend_from_slice(&called.to_be_bytes());
        reply.extend_from_slice(&pdu.to_be_bytes());
        Some(s7_pdu(0x03, reference, Some(0), &reply, &[]))
    }

    fn read(&mut self, reference: [u8; 2], items: &[ItemSpec]) -> Vec<u8> {
        let mut data = Vec::new();
        for (i, item) in items.iter().enumerate() {
            match locate(self, item) {
                Ok((area, start, len, bit)) => {
                    let memory = &self.memory[&area];
                    let (ts, length, bytes) = match (bit, item.transport) {
                        (Some(bit), _) => (0x03, 1u16, vec![memory[start] >> bit & 1]),
                        (None, 0x1C | 0x1D) => {
                            (0x09, len as u16, memory[start..start + len].to_vec())
                        }
                        (None, _) => (0x04, (len * 8) as u16, memory[start..start + len].to_vec()),
                    };
                    data.extend_from_slice(&[OK, ts]);
                    data.extend_from_slice(&length.to_be_bytes());
                    data.extend_from_slice(&bytes);
                    if bytes.len() % 2 == 1 && i + 1 < items.len() {
                        data.push(0);
                    }
                }
                Err(code) => data.extend_from_slice(&[code, 0, 0, 0]),
            }
        }
        s7_pdu(0x03, reference, Some(0), &[0x04, items.len() as u8], &data)
    }

    fn write(&mut self, reference: [u8; 2], items: &[ItemSpec], data: &[u8]) -> Option<Vec<u8>> {
        let mut codes = Vec::with_capacity(items.len());
        let mut at = 0;
        for (i, item) in items.iter().enumerate() {
            let header = data.get(at..at + 4)?;
            let length = usize::from(u16::from_be_bytes([header[2], header[3]]));
            let bytes = match header[1] {
                0x03..=0x05 => length.div_ceil(8),
                _ => length,
            };
            at += 4;
            let value = data.get(at..at + bytes)?;
            at += bytes;
            if bytes % 2 == 1 && i + 1 < items.len() {
                at += 1;
            }
            codes.push(match locate(self, item) {
                Ok((area, start, len, bit)) => {
                    let memory = self.memory.get_mut(&area)?;
                    match bit {
                        Some(bit) if bytes == 1 => {
                            let mask = 1u8 << bit;
                            if value[0] & 1 != 0 {
                                memory[start] |= mask;
                            } else {
                                memory[start] &= !mask;
                            }
                            OK
                        }
                        None if bytes == len => {
                            memory[start..start + len].copy_from_slice(value);
                            OK
                        }
                        _ => 0x07,
                    }
                }
                Err(code) => code,
            });
        }
        (at == data.len())
            .then(|| s7_pdu(0x03, reference, Some(0), &[0x05, items.len() as u8], &codes))
    }

    /// Read SZL; other userdata functions close the connection.
    fn userdata(&self, reference: [u8; 2], param: &[u8], data: &[u8]) -> Option<Vec<u8>> {
        let [0x00, 0x01, 0x12, 0x04, 0x11, 0x44, 0x01, sequence] = param else {
            return None;
        };
        let [OK, 0x09, 0x00, 0x04, i0, i1, x0, x1] = data else {
            return None;
        };
        let id = u16::from_be_bytes([*i0, *i1]);
        let index = u16::from_be_bytes([*x0, *x1]);
        let record = self
            .config
            .read_szl
            .then(|| self.szl_record(id, index))
            .flatten();
        let error: u16 = if record.is_some() { 0 } else { 0xD401 };
        let mut reply_param = vec![
            0x00, 0x01, 0x12, 0x08, 0x12, 0x84, 0x01, *sequence, 0x00, 0x00,
        ];
        reply_param.extend_from_slice(&error.to_be_bytes());
        let reply_data = match record {
            Some(record) => {
                let mut body = vec![*i0, *i1, *x0, *x1];
                body.extend_from_slice(&(record.len() as u16).to_be_bytes());
                body.extend_from_slice(&1u16.to_be_bytes());
                body.extend_from_slice(&record);
                let mut d = vec![OK, 0x09];
                d.extend_from_slice(&(body.len() as u16).to_be_bytes());
                d.extend(body);
                d
            }
            None => vec![0x0A, 0x00, 0x00, 0x00],
        };
        Some(s7_pdu(0x07, reference, None, &reply_param, &reply_data))
    }

    /// One SZL record: 0x0111 (index, MLFB[20], BGTyp, Ausbg, Ausbe) or 0x011C (index, name[32]).
    fn szl_record(&self, id: u16, index: u16) -> Option<Vec<u8>> {
        let c = &self.config;
        let text = |s: &str, len: usize| {
            let mut b: Vec<u8> = s.bytes().take(len).collect();
            b.resize(len, 0);
            b
        };
        let mut record = index.to_be_bytes().to_vec();
        match (id, index) {
            (0x0111, 0x0001) => {
                let mut mlfb = text(&c.order_number, 20);
                for b in mlfb.iter_mut().filter(|b| **b == 0) {
                    *b = b' ';
                }
                record.extend(mlfb);
                record.extend_from_slice(&[0x00, 0xC0, 0x00, 0x05, 0x00, 0x05]);
            }
            (0x0111, 0x0006) => {
                record.extend(text(&c.order_number, 20));
                record.extend_from_slice(&[0x00, 0xC0, 0x00, 0x05, 0x00, 0x05]);
            }
            (0x0111, 0x0007) => {
                record.extend(text("", 20));
                let [major, minor, patch] = c.firmware;
                record.extend_from_slice(&[0x00, 0xC0, b'V', major, minor, patch]);
            }
            (0x011C, 0x0001) => record.extend(text(&c.station_name, 32)),
            (0x011C, 0x0002) => record.extend(text(&c.module_name, 32)),
            (0x011C, 0x0003) => record.extend(text(&c.plant, 32)),
            (0x011C, 0x0005) => record.extend(text(&c.serial_number, 32)),
            (0x011C, 0x0007) => record.extend(text(&c.module_type, 32)),
            _ => return None,
        }
        Some(record)
    }
}

// ------------------------------------------------------------------------------------------------ simulator

struct Shared {
    device: Device,
    connections: HashMap<u64, TcpStream>,
    next_connection: u64,
}

/// A hook run after each request is handled and before its reply is sent.
type Hook = Box<dyn FnMut(u64) + Send>;

/// A simulated classic S7 CPU, shared by every connection to it; clones refer to the same device.
#[derive(Clone)]
pub struct S7Simulator {
    shared: Arc<Mutex<Shared>>,
    hook: Arc<Mutex<Option<Hook>>>,
}

impl std::fmt::Debug for S7Simulator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S7Simulator")
            .field("requests", &self.requests())
            .finish()
    }
}

impl S7Simulator {
    /// A simulator of this CPU.
    pub fn new(config: S7SimConfig) -> Result<Self, ConfigError> {
        Ok(S7Simulator {
            shared: Arc::new(Mutex::new(Shared {
                device: Device::new(config)?,
                connections: HashMap::new(),
                next_connection: 1,
            })),
            hook: Arc::new(Mutex::new(None)),
        })
    }

    /// A simulator configured from JSON (see [`S7SimConfig`]).
    pub fn from_json(text: &str) -> Result<Self, ConfigError> {
        Self::new(S7SimConfig::from_json(text)?)
    }

    /// A simulator configured from a JSON file.
    pub fn from_file(path: impl AsRef<std::path::Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref();
        let text = std::fs::read_to_string(path)
            .map_err(|e| ConfigError::new(format!("cannot read {}: {e}", path.display())))?;
        Self::from_json(&text)
    }

    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Serves S7comm over TCP on `addr`, e.g. `"127.0.0.1:0"` for a free port.
    pub fn serve(&self, addr: &str) -> io::Result<S7Server> {
        let listener = TcpListener::bind(addr)?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = Arc::clone(&stop);
        let sim = self.clone();
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if stopping.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                let sim = sim.clone();
                std::thread::spawn(move || sim.connection(stream));
            }
        });
        Ok(S7Server {
            addr,
            stop,
            thread: Some(thread),
        })
    }

    /// `len` bytes of an area from byte `start` (timers and counters: 2 bytes each, from timer `start / 2`).
    pub fn bytes(&self, area: S7Area, start: usize, len: usize) -> Result<Vec<u8>, ConfigError> {
        let shared = self.lock();
        let memory = shared
            .device
            .memory
            .get(&area)
            .ok_or_else(|| ConfigError::new(format!("no area {area:?}")))?;
        memory
            .get(start..start + len)
            .map(<[u8]>::to_vec)
            .ok_or_else(|| ConfigError::new(format!("{area:?} {start}+{len} is out of range")))
    }

    /// Sets bytes of an area from byte `start`.
    pub fn set_bytes(&self, area: S7Area, start: usize, bytes: &[u8]) -> Result<(), ConfigError> {
        let mut shared = self.lock();
        let memory = shared
            .device
            .memory
            .get_mut(&area)
            .ok_or_else(|| ConfigError::new(format!("no area {area:?}")))?;
        memory
            .get_mut(start..start + bytes.len())
            .ok_or_else(|| {
                ConfigError::new(format!("{area:?} {start}+{} is out of range", bytes.len()))
            })?
            .copy_from_slice(bytes);
        Ok(())
    }

    /// Injects a fault; several can be active at once.
    pub fn inject(&self, fault: S7Fault) {
        let mut shared = self.lock();
        let faults = &mut shared.device.faults;
        match fault {
            S7Fault::Delay(d) => faults.delay = d,
            S7Fault::DropReplies(n) => faults.drop_replies = faults.drop_replies.saturating_add(n),
            S7Fault::RefuseConnections => faults.refuse = true,
            S7Fault::ItemError { area, code } => faults.items.push((area, code)),
            S7Fault::HeaderError { class, code } => {
                faults.header = Some(u16::from_be_bytes([class, code]));
            }
            S7Fault::CloseConnections => {
                for (_, stream) in shared.connections.drain() {
                    let _ = stream.shutdown(Shutdown::Both);
                }
            }
        }
    }

    /// Removes every fault.
    pub fn clear_faults(&self) {
        self.lock().device.faults = Faults::default();
    }

    /// Runs `hook` with the request count after each request is handled, before its reply is sent. It may block
    /// to hold the reply; other connections wait for it.
    pub fn on_request(&self, hook: impl FnMut(u64) + Send + 'static) {
        *self.hook.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(hook));
    }

    /// Removes the [`on_request`](Self::on_request) hook.
    pub fn clear_hook(&self) {
        *self.hook.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// The number of S7 requests received so far (COTP connection requests not counted).
    pub fn requests(&self) -> u64 {
        self.lock().device.requests
    }

    /// The number of connections open now.
    pub fn connections(&self) -> usize {
        self.lock().connections.len()
    }

    /// Starts or stops keeping every request PDU (see [`S7Simulator::take_received`]).
    pub fn record(&self, on: bool) {
        let mut shared = self.lock();
        shared.device.recording = on;
        if !on {
            shared.device.log.clear();
        }
    }

    /// The request PDUs (S7 header onwards) received since recording started or the last call, in order.
    pub fn take_received(&self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.lock().device.log)
    }

    /// Runs one command of the `ciplink-sim` binary's standard input:
    /// `{"cmd": "bytes", "area": "DB", "db": 1, "start": 0, "count": 4}` (a list of bytes),
    /// `{"cmd": "set_bytes", "area": "M", "start": 10, "values": [0, 7]}`, `{"cmd": "fault", "fault": ..}`
    /// (`{"delay_ms": n}`, `{"drop_replies": n}`, `{"close_connections": true}`, `{"refuse_connections": true}`,
    /// `{"item_error": {"area": "DB", "db": 3, "code": 3}}`, `{"header_error": {"class": 129, "code": 4}}`),
    /// `{"cmd": "clear_faults"}`, `{"cmd": "requests"}`, `{"cmd": "connections"}`.
    pub fn command(&self, request: &Json) -> Result<Json, String> {
        let num = |v: &Json, name: &str| -> Result<u64, String> {
            v.get(name)
                .and_then(Json::as_u64)
                .ok_or_else(|| format!("{name} is missing or not a count"))
        };
        let area = |v: &Json| -> Result<S7Area, String> {
            let name = v
                .get("area")
                .and_then(Json::as_str)
                .ok_or("area is missing")?;
            let db = v.get("db").and_then(Json::as_u64).unwrap_or(0) as u16;
            S7Area::parse(name, db).ok_or_else(|| format!("unknown area {name:?}"))
        };
        match request.get("cmd").and_then(Json::as_str).unwrap_or("") {
            "bytes" => self
                .bytes(
                    area(request)?,
                    num(request, "start")? as usize,
                    num(request, "count")? as usize,
                )
                .map(|b| json!(b))
                .map_err(|e| e.0),
            "set_bytes" => {
                let values: Vec<u8> =
                    serde_json::from_value(request.get("values").cloned().unwrap_or(Json::Null))
                        .map_err(|e| format!("values: {e}"))?;
                self.set_bytes(area(request)?, num(request, "start")? as usize, &values)
                    .map_err(|e| e.0)?;
                Ok(Json::Null)
            }
            "fault" => {
                let spec = request.get("fault").unwrap_or(&Json::Null);
                let fault = if spec.get("delay_ms").is_some() {
                    S7Fault::Delay(Duration::from_millis(num(spec, "delay_ms")?))
                } else if spec.get("drop_replies").is_some() {
                    S7Fault::DropReplies(num(spec, "drop_replies")? as u32)
                } else if spec.get("close_connections").is_some() {
                    S7Fault::CloseConnections
                } else if spec.get("refuse_connections").is_some() {
                    S7Fault::RefuseConnections
                } else if let Some(item) = spec.get("item_error") {
                    S7Fault::ItemError {
                        area: area(item)?,
                        code: num(item, "code")? as u8,
                    }
                } else if let Some(header) = spec.get("header_error") {
                    S7Fault::HeaderError {
                        class: num(header, "class")? as u8,
                        code: num(header, "code")? as u8,
                    }
                } else {
                    return Err(format!("unknown fault {spec}"));
                };
                self.inject(fault);
                Ok(Json::Null)
            }
            "clear_faults" => {
                self.clear_faults();
                Ok(Json::Null)
            }
            "requests" => Ok(json!(self.requests())),
            "connections" => Ok(json!(self.connections())),
            other => Err(format!("unknown command {other:?}")),
        }
    }

    fn connection(&self, stream: TcpStream) {
        let _ = stream.set_nodelay(true);
        let id = {
            let mut shared = self.lock();
            let id = shared.next_connection;
            shared.next_connection += 1;
            if let Ok(clone) = stream.try_clone() {
                shared.connections.insert(id, clone);
            }
            id
        };
        let _ = self.serve_connection(stream);
        self.lock().connections.remove(&id);
    }

    fn serve_connection(&self, mut stream: TcpStream) -> io::Result<()> {
        let Some(mut conn) = self.accept(&mut stream)? else {
            let _ = stream.shutdown(Shutdown::Both);
            return Ok(());
        };
        while let Some(request) = read_pdu(&mut stream)? {
            let (outcome, requests) = {
                let mut shared = self.lock();
                let outcome = shared.device.handle(&mut conn, &request);
                (outcome, shared.device.requests)
            };
            if let Some(hook) = self
                .hook
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_mut()
            {
                hook(requests);
            }
            if outcome.close {
                break;
            }
            if !outcome.delay.is_zero() {
                std::thread::sleep(outcome.delay);
            }
            if let Some(reply) = outcome.reply {
                stream.write_all(&dt_frames(&reply, conn.tpdu))?;
            }
        }
        let _ = stream.shutdown(Shutdown::Both);
        Ok(())
    }

    /// Answers the CR: a CC echoing the TSAPs with the TPDU size, a DR, or nothing (another called TSAP than
    /// `remote_tsap`). None: not connected.
    fn accept(&self, stream: &mut TcpStream) -> io::Result<Option<Conn>> {
        let Some(cr) = read_tpkt(stream)? else {
            return Ok(None);
        };
        // TPKT (4), LI, CR code, dst ref (2), src ref (2), class, parameters
        if cr.len() < 11 || cr[5] & 0xF0 != 0xE0 {
            return Ok(None);
        }
        let li = usize::from(cr[4]);
        let params = cr.get(11..(5 + li).min(cr.len())).unwrap_or_default();
        let mut tpdu = 1024usize;
        let mut called = None;
        let mut i = 0;
        while let (Some(&code), Some(&len)) = (params.get(i), params.get(i + 1)) {
            let value = params
                .get(i + 2..i + 2 + usize::from(len))
                .unwrap_or_default();
            match (code, value) {
                (0xC0, [n]) => tpdu = 1usize << (*n).clamp(7, 13),
                (0xC2, [a, b]) => called = Some(u16::from_be_bytes([*a, *b])),
                _ => {}
            }
            i += 2 + usize::from(len);
        }
        let (refuse, own_tpdu, wanted) = {
            let shared = self.lock();
            let d = &shared.device;
            (
                d.faults.refuse,
                usize::from(d.config.tpdu),
                d.config.remote_tsap,
            )
        };
        if wanted.is_some_and(|w| called != Some(w)) {
            return Ok(None);
        }
        let refused = refuse;
        let src = [cr[9], cr[10]];
        let tpdu = tpdu.min(own_tpdu.clamp(128, 1024));
        let reply = if refused {
            vec![
                0x03, 0x00, 0x00, 0x0B, 0x06, 0x80, src[0], src[1], 0x00, 0x05, 0x00,
            ]
        } else {
            let mut cc = vec![0x00, 0xD0, src[0], src[1], 0x00, 0x05, 0x00];
            cc.extend_from_slice(&[0xC0, 0x01, tpdu.trailing_zeros() as u8]);
            // the remaining parameters (the TSAPs) as the request had them
            let mut j = 0;
            while let (Some(&code), Some(&len)) = (params.get(j), params.get(j + 1)) {
                if code != 0xC0 {
                    cc.extend_from_slice(
                        params.get(j..j + 2 + usize::from(len)).unwrap_or_default(),
                    );
                }
                j += 2 + usize::from(len);
            }
            cc[0] = (cc.len() - 1) as u8;
            let mut frame = vec![0x03, 0x00];
            frame.extend_from_slice(&((cc.len() + 4) as u16).to_be_bytes());
            frame.extend(cc);
            frame
        };
        stream.write_all(&reply)?;
        Ok((!refused).then_some(Conn { pdu: None, tpdu }))
    }
}

/// One TPKT frame; None at the end of the stream.
fn read_tpkt(stream: &mut TcpStream) -> io::Result<Option<Vec<u8>>> {
    let mut header = [0u8; 4];
    let mut got = 0;
    while got < 4 {
        let n = stream.read(&mut header[got..])?;
        if n == 0 {
            return if got == 0 {
                Ok(None)
            } else {
                Err(io::ErrorKind::UnexpectedEof.into())
            };
        }
        got += n;
    }
    let len = usize::from(u16::from_be_bytes([header[2], header[3]]));
    if header[0] != 3 || len < 7 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "bad TPKT header",
        ));
    }
    let mut frame = header.to_vec();
    frame.resize(len, 0);
    stream.read_exact(&mut frame[4..])?;
    Ok(Some(frame))
}

/// One S7 PDU from DT frames up to the one with EOT; None at the end of the stream.
fn read_pdu(stream: &mut TcpStream) -> io::Result<Option<Vec<u8>>> {
    let mut pdu = Vec::new();
    loop {
        let Some(frame) = read_tpkt(stream)? else {
            return Ok(None);
        };
        // LI 2, DT code F0, EOT bit
        if frame[4] != 2 || frame[5] != 0xF0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "COTP TPDU other than DT",
            ));
        }
        pdu.extend_from_slice(&frame[7..]);
        if frame[6] & 0x80 != 0 {
            return Ok(Some(pdu));
        }
        if pdu.len() > 65_535 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "PDU too long"));
        }
    }
}

/// DT frames of a PDU, at most `tpdu` bytes each.
fn dt_frames(pdu: &[u8], tpdu: usize) -> Vec<u8> {
    let room = tpdu - 7;
    let count = pdu.len().div_ceil(room).max(1);
    let mut out = Vec::new();
    for (i, chunk) in pdu.chunks(room).enumerate() {
        out.extend_from_slice(&[0x03, 0x00]);
        out.extend_from_slice(&((chunk.len() + 7) as u16).to_be_bytes());
        out.extend_from_slice(&[0x02, 0xF0, if i + 1 == count { 0x80 } else { 0x00 }]);
        out.extend_from_slice(chunk);
    }
    out
}

/// A running S7 server; it stops accepting connections when dropped (open connections are served until their
/// clients close them or [`S7Fault::CloseConnections`]).
pub struct S7Server {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl S7Server {
    /// The address the server listens on.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The port the server listens on.
    pub fn port(&self) -> u16 {
        self.addr.port()
    }
}

impl Drop for S7Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let mut wake = self.addr;
        if wake.ip().is_unspecified() {
            wake.set_ip(std::net::Ipv4Addr::LOCALHOST.into());
        }
        let _ = TcpStream::connect_timeout(&wake, Duration::from_secs(1));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
