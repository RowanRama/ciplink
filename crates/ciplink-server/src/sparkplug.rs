//! Eclipse Sparkplug B (3.0) for the MQTT publisher: the payload messages of `sparkplug_b.proto` written by hand
//! with prost's derive (same field numbers, only the fields the server uses; others are skipped when decoding),
//! and [`Edge`], the edge node's state: births, deaths, data by exception and the sequence numbers. `Edge` does
//! no I/O: it turns what the tag service says into the MQTT messages to send (`crate::mqtt` sends them).
//!
//! The server is one edge node; each PLC with published tags is a device, each tag a metric named as the tag
//! (without its PLC) with an alias unique in the node.

use std::collections::HashMap;
use std::sync::Arc;

use prost::Message as _;
use serde_json::Value as Json;

use crate::kinds::{PlcState, Quality};
use crate::tagservice::{TagInfo, Update};

/// The Sparkplug B topic namespace.
pub const NAMESPACE: &str = "spBv1.0";
/// The node metric a host sets to true in an NCMD to ask for births again.
pub const REBIRTH: &str = "Node Control/Rebirth";
/// The node metric that pairs an NBIRTH with its NDEATH.
pub const BD_SEQ: &str = "bdSeq";

// ------------------------------------------------------------------------------------------------ payload

/// `org.eclipse.tahu.protobuf.Payload` (fields 1 to 5).
#[derive(Clone, PartialEq, prost::Message)]
pub struct Payload {
    /// Milliseconds since the epoch.
    #[prost(uint64, optional, tag = "1")]
    pub timestamp: Option<u64>,
    /// The metrics.
    #[prost(message, repeated, tag = "2")]
    pub metrics: Vec<Metric>,
    /// 0 to 255, one more for each message of the node (not in NDEATH).
    #[prost(uint64, optional, tag = "3")]
    pub seq: Option<u64>,
    /// Optional UUID of the body.
    #[prost(string, optional, tag = "4")]
    pub uuid: Option<String>,
    /// Optional opaque body.
    #[prost(bytes = "vec", optional, tag = "5")]
    pub body: Option<Vec<u8>>,
}

/// `Payload.Metric`: fields 1 to 7 and the scalar values (10 to 16).
#[derive(Clone, PartialEq, prost::Message)]
pub struct Metric {
    /// The name (births and commands by name).
    #[prost(string, optional, tag = "1")]
    pub name: Option<String>,
    /// The alias given in the birth; data messages carry only the alias.
    #[prost(uint64, optional, tag = "2")]
    pub alias: Option<u64>,
    /// Milliseconds since the epoch of the value.
    #[prost(uint64, optional, tag = "3")]
    pub timestamp: Option<u64>,
    /// A [`DataType`] number (births).
    #[prost(uint32, optional, tag = "4")]
    pub datatype: Option<u32>,
    /// Historical value.
    #[prost(bool, optional, tag = "5")]
    pub is_historical: Option<bool>,
    /// Not to be stored.
    #[prost(bool, optional, tag = "6")]
    pub is_transient: Option<bool>,
    /// No value.
    #[prost(bool, optional, tag = "7")]
    pub is_null: Option<bool>,
    /// The value.
    #[prost(oneof = "Value", tags = "10, 11, 12, 13, 14, 15, 16")]
    pub value: Option<Value>,
}

/// The `value` oneof of a metric (the scalar members).
#[derive(Clone, PartialEq, prost::Oneof)]
pub enum Value {
    /// Int8, Int16, Int32 (two's complement in 32 bits), UInt8, UInt16, UInt32.
    #[prost(uint32, tag = "10")]
    IntValue(u32),
    /// Int64 (two's complement), UInt64, DateTime.
    #[prost(uint64, tag = "11")]
    LongValue(u64),
    /// Float.
    #[prost(float, tag = "12")]
    FloatValue(f32),
    /// Double.
    #[prost(double, tag = "13")]
    DoubleValue(f64),
    /// Boolean.
    #[prost(bool, tag = "14")]
    BooleanValue(bool),
    /// String, Text, UUID.
    #[prost(string, tag = "15")]
    StringValue(String),
    /// Bytes, File.
    #[prost(bytes = "vec", tag = "16")]
    BytesValue(Vec<u8>),
}

/// Sparkplug B data types (the ones the server uses).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum DataType {
    /// SINT
    Int8 = 1,
    /// INT
    Int16 = 2,
    /// DINT
    Int32 = 3,
    /// LINT
    Int64 = 4,
    /// USINT
    UInt8 = 5,
    /// UINT
    UInt16 = 6,
    /// UDINT
    UInt32 = 7,
    /// ULINT
    UInt64 = 8,
    /// REAL
    Float = 9,
    /// LREAL
    Double = 10,
    /// BOOL and bits
    Boolean = 11,
    /// STRING; structures, arrays and other types as JSON text
    String = 12,
}

impl DataType {
    /// The data type of a PLC type (ciplink's type names); arrays and anything else are JSON text in a String.
    pub fn of(type_name: Option<&str>, array: bool) -> DataType {
        if array {
            return DataType::String;
        }
        match type_name.map(str::to_ascii_uppercase).as_deref() {
            Some("BOOL") => DataType::Boolean,
            Some("SINT") => DataType::Int8,
            Some("INT") => DataType::Int16,
            Some("DINT") => DataType::Int32,
            Some("LINT") => DataType::Int64,
            Some("USINT") => DataType::UInt8,
            Some("UINT") => DataType::UInt16,
            Some("UDINT") => DataType::UInt32,
            Some("ULINT") => DataType::UInt64,
            Some("REAL") => DataType::Float,
            Some("LREAL") => DataType::Double,
            _ => DataType::String,
        }
    }

    /// The metric value of a JSON value of this type; None when it does not fit (published as null).
    pub fn value(self, v: &Json) -> Option<Value> {
        Some(match self {
            DataType::Boolean => Value::BooleanValue(match v {
                Json::Bool(b) => *b,
                _ => v.as_f64()? != 0.0,
            }),
            DataType::Int8 | DataType::Int16 | DataType::Int32 => {
                Value::IntValue(i32::try_from(v.as_i64()?).ok()? as u32)
            }
            DataType::UInt8 | DataType::UInt16 | DataType::UInt32 => {
                Value::IntValue(u32::try_from(v.as_u64()?).ok()?)
            }
            DataType::Int64 => Value::LongValue(v.as_i64()? as u64),
            DataType::UInt64 => Value::LongValue(v.as_u64()?),
            DataType::Float => Value::FloatValue(v.as_f64()? as f32),
            DataType::Double => Value::DoubleValue(v.as_f64()?),
            DataType::String => Value::StringValue(match v {
                Json::String(s) => s.clone(),
                other => other.to_string(),
            }),
        })
    }

    /// The JSON value of a command's metric value (`json`: a String metric holds JSON text; text that is not
    /// JSON is taken as a string).
    pub fn json(self, v: &Value, json: bool) -> Option<Json> {
        Some(match (self, v) {
            (DataType::Int8 | DataType::Int16 | DataType::Int32, Value::IntValue(i)) => {
                Json::from(*i as i32)
            }
            // some hosts send any integer as a long
            (
                DataType::Int8 | DataType::Int16 | DataType::Int32 | DataType::Int64,
                Value::LongValue(i),
            ) => Json::from(*i as i64),
            (_, Value::IntValue(i)) => Json::from(*i),
            (_, Value::LongValue(i)) => Json::from(*i),
            (_, Value::FloatValue(f)) => Json::from(f64::from(*f)),
            (_, Value::DoubleValue(f)) => Json::from(*f),
            (_, Value::BooleanValue(b)) => Json::Bool(*b),
            (_, Value::StringValue(s)) if json => {
                serde_json::from_str(s).unwrap_or_else(|_| Json::String(s.clone()))
            }
            (_, Value::StringValue(s)) => Json::String(s.clone()),
            (_, Value::BytesValue(_)) => return None,
        })
    }
}

// ------------------------------------------------------------------------------------------------ edge node

/// An MQTT message to send.
#[derive(Clone, Debug, PartialEq)]
pub struct Out {
    /// The topic.
    pub topic: String,
    /// The payload.
    pub payload: Vec<u8>,
    /// 0 or 1.
    pub qos: u8,
    /// Retained.
    pub retain: bool,
}

fn bd_seq_metric(bd_seq: u64) -> Metric {
    Metric {
        name: Some(BD_SEQ.into()),
        datatype: Some(DataType::Int64 as u32),
        value: Some(Value::LongValue(bd_seq)),
        ..Metric::default()
    }
}

/// The NDEATH of edge node `group`/`node` for a connection with this bdSeq.
pub fn ndeath(group: &str, node: &str, bd_seq: u64, now: i64) -> Out {
    let payload = Payload {
        timestamp: Some(now.max(0) as u64),
        metrics: vec![bd_seq_metric(bd_seq)],
        ..Payload::default()
    };
    Out {
        topic: format!("{NAMESPACE}/{group}/NDEATH/{node}"),
        payload: payload.encode_to_vec(),
        qos: 1,
        retain: false,
    }
}

struct MetricState {
    name: String,
    alias: u64,
    type_name: Option<String>,
    array: bool,
    /// BYTE, WORD, DWORD and LWORD values are integers (S7), not lists of bools (Logix)
    integer_words: bool,
    /// the value when good, else null
    value: Json,
    t: i64,
}

impl MetricState {
    fn datatype(&self) -> DataType {
        let word = match self
            .type_name
            .as_deref()
            .map(str::to_ascii_uppercase)
            .as_deref()
        {
            Some("BYTE") => Some(DataType::UInt8),
            Some("WORD") => Some(DataType::UInt16),
            Some("DWORD") => Some(DataType::UInt32),
            Some("LWORD") => Some(DataType::UInt64),
            _ => None,
        };
        match word {
            Some(datatype) if self.integer_words && !self.array => datatype,
            _ => DataType::of(self.type_name.as_deref(), self.array),
        }
    }

    /// The metric of the value; one never read has the time of the message.
    fn metric(&self, birth: bool, now: i64) -> Metric {
        let datatype = self.datatype();
        let value = if self.value.is_null() {
            None
        } else {
            datatype.value(&self.value)
        };
        Metric {
            name: birth.then(|| self.name.clone()),
            alias: Some(self.alias),
            timestamp: Some(if self.t > 0 { self.t } else { now }.max(0) as u64),
            datatype: birth.then_some(datatype as u32),
            is_null: value.is_none().then_some(true),
            value,
            ..Metric::default()
        }
    }
}

struct Device {
    id: String,
    metrics: Vec<MetricState>,
    /// the PLC is connected
    connected: bool,
    /// values came since it connected: it can be born
    ready: bool,
    /// its DBIRTH went out in this MQTT session
    born: bool,
}

/// What a command asks for.
#[derive(Debug, PartialEq)]
pub enum Command {
    /// Nothing the node acts on.
    None,
    /// NCMD `Node Control/Rebirth`: these births.
    Rebirth(Vec<Out>),
    /// DCMD: writes of (`<plc>/<tag>`, value).
    Writes(Vec<(String, Json)>),
}

/// The edge node: see the module docs.
pub struct Edge {
    group: String,
    node: String,
    data_qos: u8,
    devices: Vec<Device>,
    /// `<plc>/<tag>` -> (device, metric)
    index: HashMap<String, (usize, usize)>,
    seq: u8,
    bd_seq: u64,
    /// connected to the broker, NBIRTH sent
    online: bool,
}

impl Edge {
    /// The node `group`/`node` publishing these (PLC, tag) pairs; data messages go out at `data_qos`.
    pub fn new(group: &str, node: &str, data_qos: u8, tags: &[(String, String)]) -> Self {
        let mut devices: Vec<Device> = Vec::new();
        let mut index = HashMap::new();
        for (alias, (plc, tag)) in (1u64..).zip(tags) {
            let d = match devices.iter().position(|d| &d.id == plc) {
                Some(d) => d,
                None => {
                    devices.push(Device {
                        id: plc.clone(),
                        metrics: Vec::new(),
                        connected: false,
                        ready: false,
                        born: false,
                    });
                    devices.len() - 1
                }
            };
            index.insert(format!("{plc}/{tag}"), (d, devices[d].metrics.len()));
            devices[d].metrics.push(MetricState {
                name: tag.clone(),
                alias,
                type_name: None,
                array: false,
                integer_words: false,
                value: Json::Null,
                t: 0,
            });
        }
        Edge {
            group: group.to_owned(),
            node: node.to_owned(),
            data_qos,
            devices,
            index,
            seq: 0,
            bd_seq: 0,
            online: false,
        }
    }

    /// The PLCs whose BYTE, WORD, DWORD and LWORD values are integers (the S7 drivers'): their metrics are UInt8 to
    /// UInt64 instead of the JSON text of a list of bools.
    pub fn integer_words(&mut self, plcs: &[&str]) {
        for device in &mut self.devices {
            let words = plcs.contains(&device.id.as_str());
            for metric in &mut device.metrics {
                metric.integer_words = words;
            }
        }
    }

    /// The names the node subscribes, `<plc>/<tag>`.
    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<(usize, usize, &String)> =
            self.index.iter().map(|(n, &(d, m))| (d, m, n)).collect();
        names.sort();
        names.into_iter().map(|(_, _, n)| n.clone()).collect()
    }

    /// `spBv1.0/<group>/<kind>/<node>[/<device>]`.
    pub fn topic(&self, kind: &str, device: Option<&str>) -> String {
        let mut topic = format!("{NAMESPACE}/{}/{kind}/{}", self.group, self.node);
        if let Some(d) = device {
            topic.push('/');
            topic.push_str(d);
        }
        topic
    }

    fn next_seq(&mut self) -> u64 {
        let seq = self.seq;
        self.seq = self.seq.wrapping_add(1);
        u64::from(seq)
    }

    fn out(&mut self, kind: &str, device: Option<&str>, metrics: Vec<Metric>, now: i64) -> Out {
        let qos = if kind == "DDATA" { self.data_qos } else { 0 };
        let payload = Payload {
            timestamp: Some(now.max(0) as u64),
            metrics,
            seq: Some(self.next_seq()),
            ..Payload::default()
        };
        Out {
            topic: self.topic(kind, device),
            payload: payload.encode_to_vec(),
            qos,
            retain: false,
        }
    }

    /// The NDEATH of a connection with this bdSeq: the MQTT will, and what a clean stop publishes.
    pub fn death(&self, bd_seq: u64, now: i64) -> Out {
        ndeath(&self.group, &self.node, bd_seq, now)
    }

    /// Connected to the broker with this bdSeq in the will: NBIRTH, then the DBIRTH of each device ready.
    pub fn connected(&mut self, bd_seq: u64, now: i64) -> Vec<Out> {
        self.bd_seq = bd_seq;
        self.online = true;
        self.seq = 0;
        let birth = vec![
            Metric {
                timestamp: Some(now.max(0) as u64),
                ..bd_seq_metric(bd_seq)
            },
            Metric {
                name: Some(REBIRTH.into()),
                timestamp: Some(now.max(0) as u64),
                datatype: Some(DataType::Boolean as u32),
                value: Some(Value::BooleanValue(false)),
                ..Metric::default()
            },
        ];
        let mut outs = vec![self.out("NBIRTH", None, birth, now)];
        for d in 0..self.devices.len() {
            self.devices[d].born = false;
            if self.devices[d].ready {
                outs.push(self.dbirth(d, now));
            }
        }
        outs
    }

    /// The connection to the broker was lost: nothing is published until it is back.
    pub fn disconnected(&mut self) {
        self.online = false;
        for d in &mut self.devices {
            d.born = false;
        }
    }

    fn dbirth(&mut self, d: usize, now: i64) -> Out {
        self.devices[d].born = true;
        let metrics = self.devices[d]
            .metrics
            .iter()
            .map(|m| m.metric(true, now))
            .collect();
        let id = self.devices[d].id.clone();
        self.out("DBIRTH", Some(&id), metrics, now)
    }

    fn ddeath(&mut self, d: usize, now: i64) -> Out {
        self.devices[d].born = false;
        let id = self.devices[d].id.clone();
        self.out("DDEATH", Some(&id), Vec::new(), now)
    }

    /// The PLCs' connection states: a PLC that goes away is a DDEATH; one that connects is born with its first
    /// values.
    pub fn status(&mut self, states: &[(String, PlcState)], now: i64) -> Vec<Out> {
        let mut outs = Vec::new();
        for d in 0..self.devices.len() {
            let Some((_, state)) = states.iter().find(|(p, _)| *p == self.devices[d].id) else {
                continue;
            };
            let connected = *state == PlcState::Connected;
            let device = &mut self.devices[d];
            if connected && !device.connected {
                device.connected = true;
                device.ready = false;
            } else if !connected && device.connected {
                device.connected = false;
                device.ready = false;
                // not read since: null in the next DBIRTH until read again
                for m in &mut device.metrics {
                    m.value = Json::Null;
                    m.t = 0;
                }
                if device.born {
                    outs.push(self.ddeath(d, now));
                }
            }
        }
        outs
    }

    /// Types known or changed: a device already born with a changed data type is born again.
    pub fn info(&mut self, info: &[(String, TagInfo)], now: i64) -> Vec<Out> {
        let mut changed = vec![false; self.devices.len()];
        for (name, info) in info {
            let Some(&(d, m)) = self.index.get(name) else {
                continue;
            };
            let metric = &mut self.devices[d].metrics[m];
            let before = metric.datatype();
            metric.type_name.clone_from(&info.type_name);
            metric.array = info.dims.is_some();
            changed[d] |= metric.datatype() != before;
        }
        let mut outs = Vec::new();
        for (d, changed) in changed.into_iter().enumerate() {
            if changed && self.devices[d].born {
                outs.push(self.dbirth(d, now));
            }
        }
        outs
    }

    /// Changed values: the first after a PLC connects is its DBIRTH, later ones DDATA of what changed. A value
    /// that is not good is null; stale values (the PLC is going) are left out.
    pub fn values(&mut self, updates: &[(String, Arc<Update>)], now: i64) -> Vec<Out> {
        let mut changed: Vec<Vec<usize>> = vec![Vec::new(); self.devices.len()];
        for (name, update) in updates {
            let entry = &update.entry;
            // stale: the PLC is going, its DDEATH says so
            let Some(&(d, m)) = self
                .index
                .get(name)
                .filter(|_| entry.quality != Quality::Stale)
            else {
                continue;
            };
            let metric = &mut self.devices[d].metrics[m];
            metric.value = if entry.quality == Quality::Good {
                entry.value.clone()
            } else {
                Json::Null
            };
            metric.t = entry.t;
            if !changed[d].contains(&m) {
                changed[d].push(m);
            }
        }
        let mut outs = Vec::new();
        for (d, metrics) in changed.into_iter().enumerate() {
            let device = &mut self.devices[d];
            if metrics.is_empty() || !device.connected {
                continue;
            }
            if !device.ready {
                device.ready = true;
                if self.online {
                    outs.push(self.dbirth(d, now));
                }
            } else if device.born {
                let data = metrics
                    .iter()
                    .map(|&m| self.devices[d].metrics[m].metric(false, now))
                    .collect();
                let id = self.devices[d].id.clone();
                outs.push(self.out("DDATA", Some(&id), data, now));
            }
        }
        outs
    }

    /// An NCMD or DCMD received on `topic`.
    pub fn command(&mut self, topic: &str, payload: &[u8], now: i64) -> Command {
        let Ok(payload) = Payload::decode(payload) else {
            log::warn!("mqtt: {topic}: not a Sparkplug B payload");
            return Command::None;
        };
        if topic == self.topic("NCMD", None) {
            let rebirth = payload.metrics.iter().any(|m| {
                m.name.as_deref() == Some(REBIRTH) && m.value == Some(Value::BooleanValue(true))
            });
            if rebirth && self.online {
                return Command::Rebirth(self.connected(self.bd_seq, now));
            }
            return Command::None;
        }
        let prefix = self.topic("DCMD", None) + "/";
        let Some(device) = topic.strip_prefix(&prefix) else {
            return Command::None;
        };
        let Some(d) = self.devices.iter().position(|d| d.id == device) else {
            log::warn!("mqtt: DCMD for unknown device {device}");
            return Command::None;
        };
        let mut writes = Vec::new();
        for m in &payload.metrics {
            let metric = self.devices[d].metrics.iter().find(|s| {
                m.alias.is_some_and(|a| a == s.alias) || m.name.as_deref() == Some(&s.name)
            });
            let Some(metric) = metric else {
                let what = match (&m.name, m.alias) {
                    (Some(name), _) => name.clone(),
                    (None, Some(alias)) => format!("alias {alias}"),
                    (None, None) => "without a name or alias".to_owned(),
                };
                log::warn!("mqtt: DCMD for unknown metric {what} of {device}");
                continue;
            };
            // as published: a string value is plain text, anything else JSON text
            let json = metric.array || !metric.value.is_string();
            match m
                .value
                .as_ref()
                .and_then(|v| metric.datatype().json(v, json))
            {
                Some(value) => writes.push((format!("{device}/{}", metric.name), value)),
                None => log::warn!("mqtt: DCMD for {device}/{}: no usable value", metric.name),
            }
        }
        Command::Writes(writes)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::values::Entry;
    use serde_json::json;

    /// A payload encoded byte by byte from the protobuf wire format, as sparkplug_b.proto lays it out.
    #[test]
    fn payload_bytes() {
        let payload = Payload {
            timestamp: Some(1000),
            metrics: vec![
                Metric {
                    name: Some("bdSeq".into()),
                    datatype: Some(4),
                    value: Some(Value::LongValue(3)),
                    ..Metric::default()
                },
                Metric {
                    name: Some("Speed".into()),
                    alias: Some(1),
                    timestamp: Some(1000),
                    datatype: Some(9),
                    value: Some(Value::FloatValue(1.5)),
                    ..Metric::default()
                },
                Metric {
                    alias: Some(2),
                    value: Some(Value::IntValue(-1i32 as u32)),
                    ..Metric::default()
                },
                Metric {
                    alias: Some(3),
                    is_null: Some(true),
                    ..Metric::default()
                },
                Metric {
                    alias: Some(4),
                    value: Some(Value::BooleanValue(true)),
                    ..Metric::default()
                },
                Metric {
                    alias: Some(5),
                    value: Some(Value::StringValue("ok".into())),
                    ..Metric::default()
                },
            ],
            seq: Some(0),
            ..Payload::default()
        };
        #[rustfmt::skip]
        let expected: Vec<u8> = vec![
            0x08, 0xE8, 0x07,                               // 1 timestamp: varint 1000
            0x12, 0x0B,                                     // 2 metrics: 11 bytes
              0x0A, 0x05, b'b', b'd', b'S', b'e', b'q',     //   1 name "bdSeq"
              0x20, 0x04,                                   //   4 datatype Int64
              0x58, 0x03,                                   //   11 long_value 3
            0x12, 0x13,                                     // 2 metrics: 19 bytes
              0x0A, 0x05, b'S', b'p', b'e', b'e', b'd',     //   1 name "Speed"
              0x10, 0x01,                                   //   2 alias 1
              0x18, 0xE8, 0x07,                             //   3 timestamp 1000
              0x20, 0x09,                                   //   4 datatype Float
              0x65, 0x00, 0x00, 0xC0, 0x3F,                 //   12 float_value 1.5 (fixed32)
            0x12, 0x08,                                     // 2 metrics: 8 bytes
              0x10, 0x02,                                   //   2 alias 2
              0x50, 0xFF, 0xFF, 0xFF, 0xFF, 0x0F,           //   10 int_value -1 as uint32
            0x12, 0x04,                                     // 2 metrics: 4 bytes
              0x10, 0x03,                                   //   2 alias 3
              0x38, 0x01,                                   //   7 is_null true
            0x12, 0x04,                                     // 2 metrics: 4 bytes
              0x10, 0x04,                                   //   2 alias 4
              0x70, 0x01,                                   //   14 boolean_value true
            0x12, 0x06,                                     // 2 metrics: 6 bytes
              0x10, 0x05,                                   //   2 alias 5
              0x7A, 0x02, b'o', b'k',                       //   15 string_value "ok"
            0x18, 0x00,                                     // 3 seq 0
        ];
        assert_eq!(payload.encode_to_vec(), expected);
        assert_eq!(Payload::decode(expected.as_slice()).unwrap(), payload);
    }

    #[test]
    fn unknown_fields_are_skipped() {
        // a metric with metadata (8) and properties (9) we do not model, then a double_value (13)
        let bytes = [
            0x12, 0x0F, 0x42, 0x00, 0x4A, 0x00, 0x69, 0, 0, 0, 0, 0, 0, 0xF8, 0x3F, 0x10, 0x07,
        ];
        let payload = Payload::decode(bytes.as_slice()).unwrap();
        assert_eq!(payload.metrics[0].value, Some(Value::DoubleValue(1.5)));
        assert_eq!(payload.metrics[0].alias, Some(7));
    }

    #[test]
    fn data_types() {
        assert_eq!(DataType::of(Some("DINT"), false), DataType::Int32);
        assert_eq!(DataType::of(Some("real"), false), DataType::Float);
        assert_eq!(DataType::of(Some("DINT"), true), DataType::String);
        assert_eq!(DataType::of(Some("Station"), false), DataType::String);
        assert_eq!(DataType::of(None, false), DataType::String);
        let int = DataType::Int16;
        assert_eq!(int.value(&json!(-2)), Some(Value::IntValue(-2i32 as u32)));
        assert_eq!(
            int.json(&Value::IntValue(-2i32 as u32), false),
            Some(json!(-2))
        );
        assert_eq!(DataType::UInt32.value(&json!(-1)), None);
        assert_eq!(
            DataType::Int64.json(&Value::LongValue(u64::MAX), false),
            Some(json!(-1))
        );
        assert_eq!(
            DataType::String.value(&json!({"A": 1})),
            Some(Value::StringValue("{\"A\":1}".into()))
        );
        assert_eq!(
            DataType::String.json(&Value::StringValue("{\"A\":1}".into()), true),
            Some(json!({"A": 1}))
        );
        assert_eq!(
            DataType::Boolean.value(&json!(1)),
            Some(Value::BooleanValue(true))
        );
    }

    fn update(value: Json, t: i64) -> Arc<Update> {
        Update::new(Entry {
            value,
            quality: Quality::Good,
            t,
            error: None,
        })
    }

    fn decode(out: &Out) -> Payload {
        Payload::decode(out.payload.as_slice()).unwrap()
    }

    fn edge() -> Edge {
        let tags = [("P1", "Speed"), ("P1", "Count"), ("P2", "Level")]
            .map(|(p, t)| (p.to_owned(), t.to_owned()));
        Edge::new("G", "N", 1, &tags)
    }

    fn info(type_name: &str) -> TagInfo {
        TagInfo {
            type_name: Some(type_name.into()),
            dims: None,
            writable: false,
            rate_ms: 100,
            group: None,
            settings: serde_json::Map::new(),
            description: None,
        }
    }

    #[test]
    fn births_data_and_deaths() {
        let mut e = edge();
        assert_eq!(e.names(), ["P1/Speed", "P1/Count", "P2/Level"]);
        let will = e.death(0, 5);
        assert_eq!(will.topic, "spBv1.0/G/NDEATH/N");
        assert_eq!(decode(&will).seq, None);
        let outs = e.connected(0, 5);
        assert_eq!(outs.len(), 1);
        let nbirth = decode(&outs[0]);
        assert_eq!(
            (outs[0].topic.as_str(), nbirth.seq),
            ("spBv1.0/G/NBIRTH/N", Some(0))
        );
        assert_eq!(nbirth.metrics[0].name.as_deref(), Some(BD_SEQ));
        assert_eq!(nbirth.metrics[1].name.as_deref(), Some(REBIRTH));
        assert!(nbirth.metrics.iter().all(|m| m.timestamp == Some(5)));
        // P1 connects: types, then its first values are its birth
        let states = [
            ("P1".to_owned(), PlcState::Connected),
            ("P2".to_owned(), PlcState::Connecting),
        ];
        assert!(e.status(&states, 6).is_empty());
        let infos = [
            ("P1/Speed".to_owned(), info("REAL")),
            ("P1/Count".to_owned(), info("DINT")),
        ];
        assert!(e.info(&infos, 6).is_empty());
        let outs = e.values(&[("P1/Speed".into(), update(json!(1.5), 7))], 8);
        assert_eq!(outs[0].topic, "spBv1.0/G/DBIRTH/N/P1");
        let dbirth = decode(&outs[0]);
        assert_eq!(dbirth.seq, Some(1));
        assert_eq!(dbirth.metrics.len(), 2);
        assert_eq!(dbirth.metrics[0].name.as_deref(), Some("Speed"));
        assert_eq!(dbirth.metrics[0].datatype, Some(DataType::Float as u32));
        assert_eq!(dbirth.metrics[0].value, Some(Value::FloatValue(1.5)));
        assert_eq!(dbirth.metrics[1].is_null, Some(true));
        assert_eq!(dbirth.metrics[1].alias, Some(2));
        // the value's time, or the birth's for one never read
        let times: Vec<_> = dbirth.metrics.iter().map(|m| m.timestamp).collect();
        assert_eq!(times, [Some(7), Some(8)]);
        // then data by exception, alias only
        let outs = e.values(&[("P1/Count".into(), update(json!(-4), 9))], 10);
        let ddata = decode(&outs[0]);
        assert_eq!(
            (outs[0].topic.as_str(), outs[0].qos),
            ("spBv1.0/G/DDATA/N/P1", 1)
        );
        assert_eq!(ddata.seq, Some(2));
        assert_eq!(ddata.metrics[0].name, None);
        assert_eq!(ddata.metrics[0].alias, Some(2));
        assert_eq!(ddata.metrics[0].value, Some(Value::IntValue(-4i32 as u32)));
        // the PLC goes: DDEATH; nothing more until it is back and has values
        let down = [("P1".to_owned(), PlcState::Disconnected)];
        let outs = e.status(&down, 11);
        assert_eq!(outs[0].topic, "spBv1.0/G/DDEATH/N/P1");
        assert_eq!(decode(&outs[0]).seq, Some(3));
        assert!(
            e.values(&[("P1/Count".into(), update(json!(1), 12))], 12)
                .is_empty()
        );
        // a rebirth request: NBIRTH only (no device is up)
        let ncmd = Payload {
            metrics: vec![Metric {
                name: Some(REBIRTH.into()),
                value: Some(Value::BooleanValue(true)),
                ..Metric::default()
            }],
            ..Payload::default()
        };
        let Command::Rebirth(outs) = e.command("spBv1.0/G/NCMD/N", &ncmd.encode_to_vec(), 13)
        else {
            panic!("no rebirth");
        };
        assert_eq!(outs.len(), 1);
        assert_eq!(decode(&outs[0]).seq, Some(0));
    }

    #[test]
    fn seq_wraps_after_255() {
        let mut e = edge();
        e.connected(0, 1); // seq 0
        e.status(&[("P1".to_owned(), PlcState::Connected)], 1);
        e.values(&[("P1/Count".into(), update(json!(0), 1))], 1); // DBIRTH seq 1
        for i in 2..600u64 {
            let outs = e.values(&[("P1/Count".into(), update(json!(i), 1))], 1);
            assert_eq!(decode(&outs[0]).seq, Some(i % 256));
        }
    }

    #[test]
    fn reconnect_and_type_change_rebirth() {
        let mut e = edge();
        e.status(&[("P2".to_owned(), PlcState::Connected)], 1);
        // values before the broker is there: ready, born on connect
        assert!(
            e.values(&[("P2/Level".into(), update(json!(2.5), 1))], 1)
                .is_empty()
        );
        let outs = e.connected(4, 2);
        assert_eq!(outs.len(), 2);
        assert_eq!(outs[1].topic, "spBv1.0/G/DBIRTH/N/P2");
        assert_eq!(decode(&outs[0]).metrics[0].value, Some(Value::LongValue(4)));
        // the type becomes known: born again with it
        let outs = e.info(&[("P2/Level".to_owned(), info("LREAL"))], 3);
        assert_eq!(
            decode(&outs[0]).metrics[0].value,
            Some(Value::DoubleValue(2.5))
        );
        e.disconnected();
        assert!(
            e.values(&[("P2/Level".into(), update(json!(3), 4))], 4)
                .is_empty()
        );
    }

    #[test]
    fn a_reconnected_plc_is_born_with_only_what_was_read_since() {
        let mut e = edge();
        e.info(&[("P1/Speed".to_owned(), info("REAL"))], 1);
        e.connected(0, 1);
        let up = [("P1".to_owned(), PlcState::Connected)];
        e.status(&up, 1);
        let both = [
            ("P1/Speed".into(), update(json!(1.5), 2)),
            ("P1/Count".into(), update(json!(4), 2)),
        ];
        assert_eq!(decode(&e.values(&both, 2)[0]).metrics[1].is_null, None);
        e.status(&[("P1".to_owned(), PlcState::Disconnected)], 3);
        e.status(&up, 4);
        // a faster poll group first: Count is not read yet
        let outs = e.values(&[("P1/Speed".into(), update(json!(2.5), 5))], 5);
        let dbirth = decode(&outs[0]);
        assert_eq!(dbirth.metrics[0].value, Some(Value::FloatValue(2.5)));
        assert_eq!(
            (dbirth.metrics[1].is_null, &dbirth.metrics[1].value),
            (Some(true), &None)
        );
        assert_eq!(dbirth.metrics[1].timestamp, Some(5));
    }

    #[test]
    fn s7_bit_strings_are_unsigned_integers() {
        let tags = [("S7", "W"), ("S7", "B"), ("L", "W"), ("S7", "Ws")]
            .map(|(p, t)| (p.to_owned(), t.to_owned()));
        let mut e = Edge::new("G", "N", 1, &tags);
        e.integer_words(&["S7"]);
        let mut words = info("WORD");
        words.dims = Some(vec![2]);
        e.info(
            &[
                ("S7/W".to_owned(), info("WORD")),
                ("S7/B".to_owned(), info("BYTE")),
                ("L/W".to_owned(), info("WORD")),
                ("S7/Ws".to_owned(), words),
            ],
            1,
        );
        let types: Vec<DataType> = e
            .devices
            .iter()
            .flat_map(|d| d.metrics.iter().map(MetricState::datatype))
            .collect();
        // a Logix WORD is still a list of bools; an array is JSON text
        assert_eq!(
            types,
            [
                DataType::UInt16,
                DataType::UInt8,
                DataType::String,
                DataType::String
            ]
        );
        assert_eq!(
            DataType::UInt16.value(&json!(13398)),
            Some(Value::IntValue(13398))
        );
    }

    #[test]
    fn dcmd_strings_and_longs_as_published() {
        let tags = [("P1", "Msg"), ("P1", "Delta")].map(|(p, t)| (p.to_owned(), t.to_owned()));
        let mut e = Edge::new("G", "N", 1, &tags);
        e.info(
            &[
                ("P1/Msg".to_owned(), info("WSTRING")),
                ("P1/Delta".to_owned(), info("DINT")),
            ],
            1,
        );
        e.status(&[("P1".to_owned(), PlcState::Connected)], 1);
        e.values(&[("P1/Msg".into(), update(json!("12"), 1))], 1);
        let dcmd = Payload {
            metrics: vec![
                Metric {
                    alias: Some(1),
                    value: Some(Value::StringValue("34".into())),
                    ..Metric::default()
                },
                Metric {
                    alias: Some(2),
                    value: Some(Value::LongValue(-5i64 as u64)),
                    ..Metric::default()
                },
            ],
            ..Payload::default()
        };
        assert_eq!(
            e.command("spBv1.0/G/DCMD/N/P1", &dcmd.encode_to_vec(), 1),
            Command::Writes(vec![
                ("P1/Msg".into(), json!("34")),
                ("P1/Delta".into(), json!(-5))
            ])
        );
        // not read yet: JSON text, else plain text
        let mut e = Edge::new("G", "N", 1, &tags);
        e.info(&[("P1/Msg".to_owned(), info("WSTRING"))], 1);
        let dcmd = Payload {
            metrics: vec![Metric {
                alias: Some(1),
                value: Some(Value::StringValue("OK".into())),
                ..Metric::default()
            }],
            ..Payload::default()
        };
        assert_eq!(
            e.command("spBv1.0/G/DCMD/N/P1", &dcmd.encode_to_vec(), 1),
            Command::Writes(vec![("P1/Msg".into(), json!("OK"))])
        );
    }

    #[test]
    fn dcmd_writes_by_alias_or_name() {
        let mut e = edge();
        e.info(&[("P1/Count".to_owned(), info("DINT"))], 1);
        let dcmd = Payload {
            metrics: vec![
                Metric {
                    alias: Some(2),
                    value: Some(Value::IntValue(-7i32 as u32)),
                    ..Metric::default()
                },
                Metric {
                    name: Some("Speed".into()),
                    value: Some(Value::StringValue("{\"x\":1}".into())),
                    ..Metric::default()
                },
                Metric {
                    name: Some("Nope".into()),
                    value: Some(Value::BooleanValue(true)),
                    ..Metric::default()
                },
            ],
            ..Payload::default()
        };
        assert_eq!(
            e.command("spBv1.0/G/DCMD/N/P1", &dcmd.encode_to_vec(), 1),
            Command::Writes(vec![
                ("P1/Count".into(), json!(-7)),
                ("P1/Speed".into(), json!({"x": 1}))
            ])
        );
        assert_eq!(
            e.command("spBv1.0/G/DCMD/N/P9", &dcmd.encode_to_vec(), 1),
            Command::None
        );
    }
}
