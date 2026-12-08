//! A Siemens S7-1500 / S7-1200 through ciplink's [`S7PlusDriver`] (config `protocol = "s7plus"`).

use std::collections::HashSet;
use std::time::{Duration, Instant};

use ciplink::cip::TagResult;
use ciplink::prelude::*;
use ciplink::s7plus::{S7Kind, S7PlusDriver, S7PlusOptions, S7Tag};
use ciplink::session::SessionOptions;
use ciplink::{ErrorKind, TagError, Value};
use indexmap::IndexMap;
use serde_json::{Value as Json, json};

use crate::config::PlcConfig;
use crate::plc::{Catalog, Kind, Node, Plc, TypeDef};
use crate::tagpath::split_bit;

/// Least time between two browses for names the PLC did not have: after a download they may exist now. A browse
/// takes seconds on a large program and the polling waits for it, so a name that never exists costs one a minute.
const REFRESH_INTERVAL: Duration = Duration::from_secs(60);

/// A real S7 CPU over S7comm-plus with TLS. A data block's comment is its description; members have none.
pub struct S7PlusPlc {
    driver: S7PlusDriver,
    /// Lowercase names of the data blocks, as of the last catalog: only their members can be read.
    dbs: HashSet<String>,
    /// When a name the PLC did not have last made the driver browse again.
    refreshed: Option<Instant>,
}

/// What a read of one requested name is.
enum Part {
    /// The driver's result at this index of the names read; a bit (`Word.3`) takes bit n of it.
    Read(usize, Option<u32>),
    /// A data block: not readable whole.
    Container,
}

/// Bit `n` of an integer result (S7comm-plus has no bit access to a word); errors pass through.
fn bit_of(tag: &str, word: &TagResult, n: u32) -> TagResult {
    let failed = |message: String, kind| TagResult {
        tag: tag.to_owned(),
        value: None,
        data_type: None,
        error: Some(TagError::new(message, kind)),
    };
    if let Some(error) = &word.error {
        return TagResult {
            tag: tag.to_owned(),
            value: None,
            data_type: None,
            error: Some(error.clone()),
        };
    }
    let width = match word.value {
        Some(Value::SInt(_) | Value::USInt(_)) => 8,
        Some(Value::Int(_) | Value::UInt(_)) => 16,
        Some(Value::DInt(_) | Value::UDInt(_)) => 32,
        Some(Value::LInt(_) | Value::ULInt(_)) => 64,
        _ => {
            let (word, _) = split_bit(tag).unwrap_or((tag, ""));
            return failed(
                format!("{word} is not an integer: it has no bits"),
                ErrorKind::BadRequest,
            );
        }
    };
    let Some(v) = word
        .value
        .as_ref()
        .and_then(Value::as_i128)
        .filter(|_| n < width)
    else {
        return failed(
            format!("{tag}: bit out of range 0..{}", width - 1),
            ErrorKind::NotFound,
        );
    };
    TagResult {
        tag: tag.to_owned(),
        value: Some(Value::Bool((v >> n) & 1 == 1)),
        data_type: Some("BOOL".into()),
        error: None,
    }
}

impl S7PlusPlc {
    /// The driver of a configured PLC, not yet opened.
    pub fn new(cfg: &PlcConfig) -> Result<Self, String> {
        let options = S7PlusOptions::default().with_tls_fingerprint(cfg.tls_fingerprint.clone());
        // the worker reconnects, as for Logix; keep-alive stays on so a link lost while idle is found
        let session = SessionOptions {
            reconnect: false,
            ..S7PlusOptions::default_session()
        };
        let driver =
            S7PlusDriver::with_session(&cfg.path, options, session).map_err(|e| e.to_string())?;
        Ok(S7PlusPlc {
            driver,
            dbs: HashSet::new(),
            refreshed: None,
        })
    }
}

fn node_of(tag: &S7Tag, member: bool) -> Node {
    let string = ["STRING", "WSTRING"]
        .iter()
        .any(|s| tag.type_name.eq_ignore_ascii_case(s));
    let kind = match tag.kind {
        // one type for a STRING or WSTRING, scalar, element or array
        _ if string => Kind::String,
        S7Kind::String => Kind::String,
        S7Kind::Struct | S7Kind::DataBlock | S7Kind::Area => Kind::Struct,
        S7Kind::Elementary => Kind::Atomic,
    };
    Node {
        type_name: tag.type_name.clone(),
        kind,
        dims: tag.dims.iter().map(|&d| u64::from(d)).collect(),
        member,
        instance_id: None,
        structure_size: None,
        bool_words: false,
        lower: tag.lower_bounds.iter().map(|&l| i64::from(l)).collect(),
    }
}

impl Plc for S7PlusPlc {
    fn open(&mut self) -> Result<(), String> {
        match self.driver.open() {
            Ok(true) => Ok(()),
            Ok(false) => Err("the PLC refused the connection".to_owned()),
            Err(e) => Err(e.to_string()),
        }
    }

    fn close(&mut self) {
        let _ = self.driver.close();
    }

    fn read(&mut self, tags: &[&str]) -> Result<Vec<TagResult>, String> {
        let mut names: Vec<&str> = Vec::new();
        let mut parts = Vec::with_capacity(tags.len());
        for tag in tags {
            let (name, bit) = match split_bit(tag) {
                Some((word, n)) => (word, Some(n.parse().unwrap_or(u32::MAX))),
                None => (*tag, None),
            };
            if bit.is_none() && self.dbs.contains(&name.trim_matches('"').to_lowercase()) {
                parts.push(Part::Container);
                continue;
            }
            let index = names.iter().position(|n| *n == name).unwrap_or_else(|| {
                names.push(name);
                names.len() - 1
            });
            parts.push(Part::Read(index, bit));
        }
        let results = if names.is_empty() {
            Vec::new()
        } else {
            self.driver.read(&names).map_err(|e| e.to_string())?
        };
        let mut out = Vec::with_capacity(tags.len());
        for (tag, part) in tags.iter().zip(parts) {
            out.push(match part {
                Part::Read(i, None) => {
                    let mut result = results.get(i).cloned().ok_or("no read result")?;
                    result.tag = (*tag).to_owned();
                    result
                }
                Part::Read(i, Some(n)) => bit_of(tag, results.get(i).ok_or("no read result")?, n),
                // missing, as the docs promise for what can't be read from outside: not polled every cycle
                Part::Container => TagResult {
                    tag: (*tag).to_owned(),
                    value: None,
                    data_type: None,
                    error: Some(TagError::new(
                        format!("{tag} is a data block: read its members"),
                        ErrorKind::NotFound,
                    )),
                },
            });
        }
        // a name the PLC doesn't have may come with a download: browse again (the worker reloads the catalog when
        // the tags version changes), at most once a REFRESH_INTERVAL
        let unknown = results.iter().any(|r| {
            r.error
                .as_ref()
                .is_some_and(|e| e.kind == ErrorKind::NotFound)
        });
        if unknown
            && self
                .refreshed
                .is_none_or(|t| t.elapsed() >= REFRESH_INTERVAL)
        {
            self.refreshed = Some(Instant::now());
            match self.driver.refresh_tags() {
                Ok(true) => {
                    log::info!("browsed again for a name the PLC did not have: tags changed")
                }
                Ok(false) => {}
                Err(e) => log::info!("browse for a name the PLC did not have failed: {e}"),
            }
        }
        Ok(out)
    }

    fn write(&mut self, tag: &str, value: &Value) -> Result<TagResult, String> {
        if split_bit(tag).is_some() {
            // a read-modify-write of the word would race the PLC's own writes to its other bits
            return Ok(TagResult {
                tag: tag.to_owned(),
                value: None,
                data_type: None,
                error: Some(TagError::new(
                    format!(
                        "{tag}: a bit of a word can't be written over S7comm-plus (the PLC has no bit access to \
                         it): write the whole word, or use a BOOL"
                    ),
                    ErrorKind::BadRequest,
                )),
            });
        }
        let mut results = self
            .driver
            .write(&[(tag, value.clone())])
            .map_err(|e| e.to_string())?;
        results.pop().ok_or_else(|| "no write result".to_owned())
    }

    fn catalog(&mut self) -> Catalog {
        let top = self.driver.tags();
        self.dbs = top
            .iter()
            .filter(|(_, t)| t.kind == S7Kind::DataBlock)
            .map(|(name, _)| name.to_lowercase())
            .collect();
        let tags = top
            .iter()
            .map(|(name, t)| (name.clone(), node_of(t, false)))
            .collect();
        let types: IndexMap<String, TypeDef> = self
            .driver
            .data_types()
            .into_iter()
            .map(|(name, t)| {
                let members: IndexMap<String, Node> = t
                    .members
                    .iter()
                    .map(|(m, tag)| (m.clone(), node_of(tag, true)))
                    .collect();
                let public = members.keys().cloned().collect();
                let def = TypeDef {
                    members,
                    public,
                    ..TypeDef::default()
                };
                (name, def)
            })
            .collect();
        let mut catalog = Catalog::new(self.version(), tags, types);
        catalog.containers.clone_from(&self.dbs);
        catalog
    }

    fn version(&mut self) -> Json {
        json!(self.driver.tags_version())
    }

    fn connection_size(&self) -> usize {
        0
    }

    fn session_stats(&self) -> Option<ciplink::session::SessionStats> {
        Some(self.driver.stats())
    }

    fn describes(&self) -> bool {
        true
    }

    /// The block comment of a data block's own name (as the driver matches it: quotes stripped, any case); None
    /// for everything else (member comments are not read).
    fn descriptions(&mut self, tags: &[&str]) -> Result<Vec<Option<String>>, String> {
        let top = self.driver.tags();
        Ok(tags
            .iter()
            .map(|t| {
                let t = t.trim_matches('"');
                top.get(t)
                    .or_else(|| {
                        top.iter()
                            .find(|(name, _)| name.eq_ignore_ascii_case(t))
                            .map(|(_, tag)| tag)
                    })
                    .and_then(|tag| tag.description.clone())
            })
            .collect())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use ciplink_sim::s7plus::{S7PlusFault, S7PlusSimulator};

    /// Invented names only.
    const CONFIG: &str = r#"{"s7plus": {
      "name": "PLC_Line1",
      "types": {"Recipe": {"members": {"Speed": "REAL", "Name": "STRING[10]"}}},
      "dbs": [{"name": "Line1", "number": 5, "members": {
        "Speed": {"type": "REAL", "value": 1.5},
        "Items": "ARRAY[1..10] OF INT",
        "Recipe": "Recipe"}, "comment": "Line one"}],
      "areas": {"M": {"Mode": {"type": "INT", "value": 3}}}
    }}"#;

    fn cfg(path: String, pin: Option<String>) -> PlcConfig {
        PlcConfig {
            name: "S7".into(),
            path,
            protocol: "s7plus".into(),
            tls_fingerprint: pin,
            ..PlcConfig::default()
        }
    }

    #[test]
    fn serves_catalog_reads_and_writes_from_the_simulator() {
        let sim = S7PlusSimulator::from_json(CONFIG).unwrap();
        let server = sim.serve("127.0.0.1:0").unwrap();
        let cfg = cfg(format!("127.0.0.1:{}", server.port()), None);
        let mut plc = crate::factory(false)(&cfg).unwrap();
        plc.open().unwrap();
        assert!(plc.describes());
        assert_eq!(
            plc.descriptions(&["Line1", "\"line1\"", "Line1.Speed", "Mode"])
                .unwrap(),
            vec![
                Some("Line one".to_owned()),
                Some("Line one".to_owned()),
                None,
                None
            ]
        );
        assert_eq!(plc.connection_size(), 0);

        let catalog = plc.catalog();
        let names: Vec<&String> = catalog.tags.keys().collect();
        assert_eq!(names, ["Line1", "Mode"]);
        assert_eq!(catalog.info("Mode").unwrap().type_name, "INT");
        assert_eq!(catalog.info("Line1.Speed").unwrap().kind, Kind::Atomic);
        assert_eq!(catalog.info("Line1.Items[3]").unwrap().dims, vec![10]);
        // /tags keeps the declared lower bound
        let db_type = &catalog.tags["Line1"].type_name;
        assert_eq!(
            catalog.type_map()[db_type]["members"]["Items"],
            json!({"type": "INT", "dims": [10], "lower": [1]})
        );
        assert_eq!(catalog.info("Line1.Recipe").unwrap().kind, Kind::Struct);
        assert_eq!(
            catalog.info("Line1.Recipe.Name").unwrap().kind,
            Kind::String
        );
        assert_eq!(
            catalog.tag_list()[1],
            json!({"name": "Mode", "type": "INT"})
        );

        let r = plc.read(&["Line1.Speed", "Mode", "Line1.Nope"]).unwrap();
        assert_eq!(r[0].value, Some(Value::Real(1.5)));
        assert_eq!(r[1].value, Some(Value::Int(3)));
        assert!(r[2].error.is_some());
        let w = plc.write("Mode", &Value::LInt(-7)).unwrap();
        assert!(w.error.is_none(), "{:?}", w.error);
        assert_eq!(sim.value("Mode").unwrap(), json!(-7));

        // a dropped link is an Err for the worker, and the version survives a reconnect to the same program
        let version = plc.version();
        sim.inject(S7PlusFault::CloseConnections);
        sim.clear_faults();
        let mut lost = false;
        for _ in 0..100 {
            if plc.read(&["Mode"]).is_err() {
                lost = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(lost);
        plc.close();
        plc.open().unwrap();
        assert_eq!(plc.version(), version);
        assert_eq!(plc.read(&["Mode"]).unwrap()[0].value, Some(Value::Int(-7)));
        plc.close();
    }

    #[test]
    fn bits_data_blocks_and_unknown_names() {
        let config = r#"{"s7plus": {
          "dbs": [{"name": "Line1", "number": 5, "members": {
            "Status": {"type": "WORD", "value": 513}, "Speed": {"type": "REAL", "value": 1.5},
            "Ws": "WSTRING", "Wa": "ARRAY[1..2] OF WSTRING"}}]
        }}"#;
        let sim = S7PlusSimulator::from_json(config).unwrap();
        let server = sim.serve("127.0.0.1:0").unwrap();
        let mut plc = S7PlusPlc::new(&cfg(format!("127.0.0.1:{}", server.port()), None)).unwrap();
        plc.open().unwrap();
        let catalog = plc.catalog();
        assert!(catalog.is_container("line1") && !catalog.is_container("Line1.Speed"));
        // one client type for every string, scalar or element
        for name in ["Line1.Ws", "Line1.Wa[1]"] {
            assert_eq!(
                catalog.info(name).unwrap().client_type(),
                "STRING",
                "{name}"
            );
        }

        // a bit is read from its word; the word and other names of the call are read once
        let r = plc
            .read(&[
                "Line1.Status.0",
                "Line1.Status.9",
                "Line1.Status.1",
                "Line1.Status",
                "Line1.Status.16",
            ])
            .unwrap();
        let values: Vec<_> = r[..4].iter().map(|r| r.value.clone()).collect();
        assert_eq!(
            values,
            [
                Some(Value::Bool(true)),
                Some(Value::Bool(true)),
                Some(Value::Bool(false)),
                Some(Value::UInt(513))
            ]
        );
        assert_eq!(r[0].tag, "Line1.Status.0");
        assert_eq!(r[4].error.as_ref().unwrap().kind, ErrorKind::NotFound);
        let e = plc.read(&["Line1.Speed.0"]).unwrap()[0]
            .error
            .clone()
            .unwrap();
        assert_eq!(e.message, "Line1.Speed is not an integer: it has no bits");

        // a bit is never written through a read-modify-write
        let w = plc.write("Line1.Status.3", &Value::Bool(true)).unwrap();
        assert_eq!(w.error.unwrap().kind, ErrorKind::BadRequest);
        assert_eq!(sim.value("Line1.Status").unwrap(), json!(513));

        // a data block is missing (not polled each cycle), and never sent to the PLC
        let before = sim.requests();
        let r = plc.read(&["Line1", "\"line1\""]).unwrap();
        assert!(
            r.iter()
                .all(|r| r.error.as_ref().unwrap().kind == ErrorKind::NotFound)
        );
        assert_eq!(sim.requests(), before);

        // a name the PLC doesn't have browses again (a download may have added it), at most once a minute; the
        // worker reloads the catalog when the version changes
        let version = plc.version();
        sim.change_program();
        let before = sim.requests();
        plc.read(&["Line1.Nope"]).unwrap();
        let browsed = sim.requests() - before;
        assert!(browsed > 1, "{browsed}");
        assert_ne!(plc.version(), version);
        let before = sim.requests();
        plc.read(&["Line1.Nope"]).unwrap();
        assert!(sim.requests() - before <= 1, "no browse");
        plc.close();
    }

    #[test]
    fn a_wrong_pin_fails_open() {
        let sim = S7PlusSimulator::from_json(CONFIG).unwrap();
        let server = sim.serve("127.0.0.1:0").unwrap();
        let cfg = cfg(
            format!("127.0.0.1:{}", server.port()),
            Some("00".repeat(32)),
        );
        let mut plc = S7PlusPlc::new(&cfg).unwrap();
        assert!(plc.open().unwrap_err().contains("does not match"));
    }
}
