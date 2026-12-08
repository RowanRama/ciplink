//! Classic S7 PLCs (`protocol = "s7"`): ciplink's [`S7Driver`] with the tag names of `[plc.X.s7.tags]` (name =
//! address). Names not in that table are read as addresses (`DB1.DBW2:INT`), but only named tags are in the
//! catalog.

use std::time::Duration;

use ciplink::cip::TagResult;
use ciplink::prelude::*;
use ciplink::s7::{Address, Area, S7Driver, S7Options, S7Type};
use ciplink::session::SessionOptions;
use ciplink::{ErrorKind, TagError, Value};
use indexmap::IndexMap;
use serde_json::{Map, Value as Json};

use crate::config::PlcConfig;
use crate::plc::{Catalog, Kind, Node, Plc};
use crate::tagpath::split_bit;

/// A classic S7 CPU through ciplink's [`S7Driver`].
pub struct S7Plc {
    driver: S7Driver,
    /// Tag name -> address, in config order.
    tags: IndexMap<String, Address>,
}

/// The driver options, keep-alive and tags of a `[plc.X.s7]` table.
pub(crate) type Table = (S7Options, Option<Duration>, IndexMap<String, Address>);

/// Reads a `[plc.X.s7]` table.
pub(crate) fn options(table: &Map<String, Json>) -> Result<Table, String> {
    let mut driver = Map::new();
    let mut keep_alive = Some(Duration::from_secs(30));
    let mut tags = IndexMap::new();
    for (key, value) in table {
        match key.as_str() {
            "tags" => {
                let table = value.as_object().ok_or("tags must be a table")?;
                for (name, address) in table {
                    let text = address
                        .as_str()
                        .ok_or_else(|| format!("tags.{name} must be an address string"))?;
                    let address = Address::parse(text).map_err(|e| format!("tags.{name}: {e}"))?;
                    tags.insert(name.clone(), address);
                }
            }
            "keep_alive" => {
                keep_alive = match value.as_f64() {
                    Some(s) if s > 0.0 => Some(
                        Duration::try_from_secs_f64(s)
                            .map_err(|_| "keep_alive is out of range".to_owned())?,
                    ),
                    Some(_) => None,
                    None => return Err("keep_alive must be seconds (0: off)".to_owned()),
                };
            }
            "socket_timeout" | "rack" | "slot" | "connection_type" | "local_tsap"
            | "remote_tsap" | "pdu_size" | "max_items" => {
                driver.insert(key.clone(), value.clone());
            }
            other => return Err(format!("unknown key {other}")),
        }
    }
    let options = serde_json::from_value(Json::Object(driver)).map_err(|e| e.to_string())?;
    Ok((options, keep_alive, tags))
}

impl S7Plc {
    /// The driver of a configured PLC, not yet opened.
    pub fn new(cfg: &PlcConfig) -> Result<Self, String> {
        let (options, keep_alive, tags) =
            options(&cfg.s7).map_err(|e| format!("plc.{}.s7: {e}", cfg.name))?;
        // the worker reconnects (and Plc::read returns Err on a lost link); keep-alive stays on
        let session = SessionOptions {
            reconnect: false,
            keep_alive,
            ..SessionOptions::default()
        };
        let driver =
            S7Driver::with_session(&cfg.path, options, session).map_err(|e| e.to_string())?;
        Ok(S7Plc { driver, tags })
    }

    /// A tag name's address, ignoring case as the rest of the server does.
    fn named(&self, name: &str) -> Option<&Address> {
        self.tags.get(name).or_else(|| {
            self.tags
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, a)| a)
        })
    }

    /// The address of a tag name, of one element of an array tag (`Counts[2]`, from 0) or of a bit of an integer
    /// tag or element (`Status.3`, `Counts[2].15`); None for anything else, which is read as an address itself.
    fn resolve(&self, tag: &str) -> Result<Option<Address>, TagError> {
        if let Some(a) = self.named(tag) {
            return Ok(Some(*a));
        }
        if let Some((word, bit)) = split_bit(tag) {
            let Some(a) = self.resolve(word)? else {
                return Ok(None);
            };
            return bit_of(&a, bit).map(Some).map_err(|mut e| {
                e.message = format!("{tag}: {}", e.message);
                e
            });
        }
        let Some((name, index)) = tag
            .strip_suffix(']')
            .and_then(|t| t.split_once('['))
            .and_then(|(n, i)| Some((n, i.trim().parse::<u32>().ok()?)))
        else {
            return Ok(None);
        };
        match self.named(name) {
            Some(a) if a.count > 1 => element(a, index).map(Some).ok_or_else(|| {
                TagError::new(
                    format!("{tag}: index out of range 0..{}", a.count - 1),
                    ErrorKind::NotFound,
                )
            }),
            _ => Ok(None),
        }
    }
}

/// The address of bit `bit` (0 = least significant) of an integer value, an S7 bit address the CPU writes alone
/// (no read-modify-write of the word): S7 integers are big-endian, so bit 0 is in the last byte.
fn bit_of(a: &Address, bit: &str) -> Result<Address, TagError> {
    let integer = matches!(
        a.data_type,
        S7Type::Byte
            | S7Type::Word
            | S7Type::DWord
            | S7Type::LWord
            | S7Type::SInt
            | S7Type::USInt
            | S7Type::Int
            | S7Type::UInt
            | S7Type::DInt
            | S7Type::UDInt
            | S7Type::LInt
            | S7Type::ULInt
    );
    if !integer || a.count != 1 || matches!(a.area, Area::Timer | Area::Counter) {
        return Err(TagError::new(
            format!("a {} has no bits", a.data_type.name()),
            ErrorKind::BadRequest,
        ));
    }
    let size = a.data_type.size() as u32;
    let bit = bit
        .parse::<u32>()
        .ok()
        .filter(|&b| b < size * 8)
        .ok_or_else(|| {
            TagError::new(
                format!("bit out of range 0..{}", size * 8 - 1),
                ErrorKind::NotFound,
            )
        })?;
    Ok(Address {
        start: a.start + size - 1 - bit / 8,
        bit: Some((bit % 8) as u8),
        data_type: S7Type::Bool,
        count: 1,
        ..*a
    })
}

/// A failed result of `tag`.
fn failed(tag: &str, error: TagError) -> TagResult {
    TagResult {
        tag: tag.to_owned(),
        value: None,
        data_type: None,
        error: Some(error),
    }
}

/// Element `index` (from 0) of an array address, None past its end.
fn element(a: &Address, index: u32) -> Option<Address> {
    if index >= u32::from(a.count) {
        return None;
    }
    let (start, bit) = match (a.data_type, a.bit) {
        // BOOL arrays are consecutive bits
        (S7Type::Bool, Some(bit)) => {
            let n = u32::from(bit) + index;
            (a.start + n / 8, Some((n % 8) as u8))
        }
        // timers and counters by number
        _ if matches!(a.area, Area::Timer | Area::Counter) => (a.start + index, a.bit),
        (t, bit) => (a.start + index * t.size() as u32, bit),
    };
    Some(Address {
        start,
        bit,
        count: 1,
        ..*a
    })
}

impl Plc for S7Plc {
    fn open(&mut self) -> Result<(), String> {
        match self.driver.open() {
            Ok(true) => Ok(()),
            Ok(false) => Err("the CPU refused the connection: check rack and slot".to_owned()),
            Err(e) => Err(e.to_string()),
        }
    }

    fn close(&mut self) {
        let _ = self.driver.close();
    }

    fn read(&mut self, tags: &[&str]) -> Result<Vec<TagResult>, String> {
        // a name that can't resolve (an index past an array's end) is its own error, the others are read
        let resolved: Vec<Result<String, TagError>> = tags
            .iter()
            .map(|t| {
                Ok(self
                    .resolve(t)?
                    .map_or_else(|| (*t).to_owned(), |a| a.to_string()))
            })
            .collect();
        let refs: Vec<&str> = resolved.iter().filter_map(|r| r.as_deref().ok()).collect();
        let mut read = if refs.is_empty() {
            Vec::new()
        } else {
            self.driver.read(&refs).map_err(|e| e.to_string())?
        }
        .into_iter();
        let mut results = Vec::with_capacity(tags.len());
        for (tag, r) in tags.iter().zip(resolved) {
            results.push(match r {
                Ok(_) => {
                    let mut result = read.next().ok_or("no read result")?;
                    result.tag = (*tag).to_owned();
                    result
                }
                Err(error) => failed(tag, error),
            });
        }
        Ok(results)
    }

    fn write(&mut self, tag: &str, value: &Value) -> Result<TagResult, String> {
        let address = match self.resolve(tag) {
            Ok(Some(address)) => address.to_string(),
            Ok(None) => tag.to_owned(),
            Err(error) => return Ok(failed(tag, error)),
        };
        let mut results = self
            .driver
            .write(&[(address.as_str(), value.clone())])
            .map_err(|e| e.to_string())?;
        let mut result = results.pop().ok_or_else(|| "no write result".to_owned())?;
        // the driver's message names the address: name the tag the client wrote instead
        if let Some(error) = &mut result.error
            && address != tag
        {
            error.message = error.message.replace(&address, tag);
        }
        result.tag = tag.to_owned();
        Ok(result)
    }

    /// One tag per `[plc.X.s7.tags]` entry.
    fn catalog(&mut self) -> Catalog {
        let tags: IndexMap<String, Node> = self
            .tags
            .iter()
            .map(|(name, a)| {
                let string = matches!(a.data_type, S7Type::String(_) | S7Type::WString(_));
                let node = Node {
                    type_name: a.data_type.name(),
                    kind: if string { Kind::String } else { Kind::Atomic },
                    dims: if a.count > 1 {
                        vec![u64::from(a.count)]
                    } else {
                        Vec::new()
                    },
                    member: false,
                    instance_id: None,
                    structure_size: string.then_some(a.data_type.size() as u64),
                    bool_words: false,
                    lower: Vec::new(),
                };
                (name.clone(), node)
            })
            .collect();
        Catalog::new(Json::Null, tags, IndexMap::new())
    }

    fn version(&mut self) -> Json {
        Json::Null // the tag table is the config's
    }

    fn connection_size(&self) -> usize {
        0
    }

    fn session_stats(&self) -> Option<ciplink::session::SessionStats> {
        Some(self.driver.stats())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use ciplink_sim::s7::{S7Area, S7Fault, S7Simulator};
    use serde_json::json;
    use std::path::Path;

    fn cfg(path: String, s7: Json) -> PlcConfig {
        PlcConfig {
            name: "Line".into(),
            path,
            protocol: "s7".into(),
            s7: s7.as_object().cloned().unwrap_or_default(),
            ..PlcConfig::default()
        }
    }

    #[test]
    fn array_elements_have_their_own_address() {
        let at = |a: &str, i| element(&Address::parse(a).unwrap(), i).map(|e| e.to_string());
        assert_eq!(at("DB1.DBW0:INT{3}", 2), Some("DB1.DBW4:INT".into()));
        assert_eq!(at("DB1.DBX0.6:BOOL{4}", 3), Some("DB1.DBX1.1".into()));
        assert_eq!(at("T5{3}", 1), Some("T6".into()));
        assert_eq!(at("DB1.DBW0:INT{3}", 3), None);
    }

    #[test]
    fn config_protocol_and_options() {
        let text = "[plc.Line]\nprotocol = \"s7\"\npath = \"192.0.2.10\"\n\
                    [plc.Line.s7]\nslot = 2\npdu_size = 480\nkeep_alive = 0\n\
                    [plc.Line.s7.tags]\nSpeed = \"DB1.DBD0:REAL\"\nRun = \"M0.0\"\n";
        let config =
            crate::config::parse_config(&toml::from_str(text).unwrap(), Path::new("base")).unwrap();
        let line = &config.plcs["Line"];
        assert_eq!(line.protocol, "s7");
        let (o, keep_alive, tags) = options(&line.s7).unwrap();
        assert_eq!((o.rack, o.slot, o.pdu_size), (0, 2, 480));
        assert_eq!(keep_alive, None);
        assert_eq!(tags["Speed"].to_string(), "DB1.DBD0:REAL");
        let bad = |s7: Json| S7Plc::new(&cfg("192.0.2.10".into(), s7)).err().unwrap();
        assert!(bad(json!({"tags": {"X": "nonsense"}})).contains("tags.X"));
        assert!(bad(json!({"bogus": 1})).contains("unknown key bogus"));
        // a duration too long for the clock is a config error, not a panic in the worker
        assert!(bad(json!({"keep_alive": 1e300})).contains("keep_alive is out of range"));
        assert!(bad(json!({"slot": "two"})).contains("plc.Line.s7"));
    }

    #[test]
    fn serves_catalog_reads_and_writes_from_the_simulator() {
        let sim = S7Simulator::from_json(
            r#"{"s7": {"dbs": [{"number": 1, "size": 64, "data": {"0": "3fc00000", "4": "0a0268690000"}}]}}"#,
        )
        .unwrap();
        let server = sim.serve("127.0.0.1:0").unwrap();
        let s7 = json!({"slot": 2, "tags": {
            "Speed": "DB1.DBD0:REAL", "Label": "DB1.DBB4:STRING[10]", "Counts": "DB1.DBW20:INT{3}", "Run": "M0.0",
            "Longs": "DB1.DBD24:DWORD{2}", "Status": "DB1.DBW40:WORD"}});
        let mut plc =
            crate::factory(false)(&cfg(format!("127.0.0.1:{}", server.port()), s7)).unwrap();
        plc.open().unwrap();
        assert_eq!(plc.connection_size(), 0);
        let catalog = plc.catalog();
        let names: Vec<&String> = catalog.tags.keys().collect();
        assert_eq!(
            names,
            ["Speed", "Label", "Counts", "Run", "Longs", "Status"]
        );
        assert_eq!(catalog.info("Speed").unwrap().type_name, "REAL");
        assert_eq!(catalog.info("Label").unwrap().kind, Kind::String);
        assert_eq!(catalog.info("Counts").unwrap().dims, vec![3]);
        let longs = catalog.info("Longs").unwrap(); // integers, not a Logix BOOL array
        assert_eq!(
            (longs.client_type(), longs.client_dims()),
            ("DWORD", vec![2])
        );

        let r = plc.read(&["Speed", "Label", "MW100", "Nope"]).unwrap();
        assert_eq!(r[0].tag, "Speed");
        assert_eq!(r[0].value, Some(Value::Real(1.5)));
        assert_eq!(r[1].value, Some(Value::String("hi".into())));
        assert_eq!(
            r[2].value,
            Some(Value::UInt(0)),
            "a plain address works too"
        );
        assert!(r[3].error.is_some());
        let w = plc.write("Run", &Value::Bool(true)).unwrap();
        assert!(w.error.is_none(), "{:?}", w.error);
        assert_eq!(w.tag, "Run");
        assert_eq!(sim.bytes(S7Area::Marker, 0, 1).unwrap(), [1]);

        // names ignore case, as everywhere else in the server
        let r = plc.read(&["speed", "COUNTS[1]"]).unwrap();
        assert_eq!(r[0].tag, "speed");
        assert_eq!(r[0].value, Some(Value::Real(1.5)));
        assert!(r[1].error.is_none(), "{:?}", r[1].error);
        // an element past the end keeps its own message, and the other tags of the call are read
        let r = plc.read(&["Counts[3]", "Speed"]).unwrap();
        let e = r[0].error.as_ref().unwrap();
        assert_eq!(
            (e.message.as_str(), e.kind),
            ("Counts[3]: index out of range 0..2", ErrorKind::NotFound)
        );
        assert_eq!(r[1].value, Some(Value::Real(1.5)));

        // a bit of a word is the CPU's own bit: written alone, no read-modify-write
        let w = plc.write("Status.9", &Value::Bool(true)).unwrap();
        assert!(w.error.is_none(), "{:?}", w.error);
        assert_eq!(sim.bytes(S7Area::Db(1), 40, 2).unwrap(), [0x02, 0x00]);
        let w = plc.write("status.0", &Value::Bool(true)).unwrap();
        assert!(w.error.is_none(), "{:?}", w.error);
        let r = plc
            .read(&[
                "Status",
                "Status.9",
                "Status.1",
                "Counts[1].15",
                "Status.16",
                "Speed.0",
            ])
            .unwrap();
        assert_eq!(r[0].value, Some(Value::UInt(0x0201)));
        assert_eq!(r[1].value, Some(Value::Bool(true)));
        assert_eq!(r[2].value, Some(Value::Bool(false)));
        assert_eq!(r[3].value, Some(Value::Bool(false)));
        let kinds: Vec<_> = r[4..]
            .iter()
            .map(|r| r.error.as_ref().unwrap().kind)
            .collect();
        assert_eq!(kinds, [ErrorKind::NotFound, ErrorKind::BadRequest]);
        assert_eq!(
            r[5].error.as_ref().unwrap().message,
            "Speed.0: a REAL has no bits"
        );
        // a write the driver refuses names the tag, not its address
        let w = plc.write("Counts[0]", &Value::DInt(70000)).unwrap();
        let message = &w.error.unwrap().message;
        assert!(
            message.contains("Counts[0]") && !message.contains("DBW"),
            "{message}"
        );
        assert!(plc.session_stats().unwrap().requests >= 3);

        // a dropped link is an Err for the worker
        sim.inject(S7Fault::CloseConnections);
        assert!(plc.read(&["Speed"]).is_err());
        plc.close();
        plc.open().unwrap();
        assert_eq!(
            plc.read(&["Speed"]).unwrap()[0].value,
            Some(Value::Real(1.5))
        );
        plc.close();
    }
}
