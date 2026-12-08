//! Reads the TOML config file (the same format as the Python ciplink-tagserver).

use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use serde_json::{Map, Value as Json};

use crate::rules::Resolver;

/// One `[plc.NAME]` table.
#[derive(Clone, Debug, Default)]
pub struct PlcConfig {
    /// The PLC's name in the config, the `<plc>` of qualified tag names.
    pub name: String,
    /// A ciplink path, e.g. `"10.0.0.5"` or `"10.0.0.5/1/3"`.
    pub path: String,
    /// The driver: `"logix"` (the default), `"modbus"` (Modbus TCP or RTU), `"s7plus"` (Siemens S7-1500 /
    /// S7-1200 over TLS) or `"s7"` (classic S7comm: S7-300 / S7-400, S7-1200 / S7-1500 with PUT/GET).
    pub protocol: String,
    /// `"s7plus"`: the SHA-256 fingerprint of the PLC certificate to require; None accepts any.
    pub tls_fingerprint: Option<String>,
    /// Optional tag cache file for fast restarts.
    pub tag_cache_file: Option<PathBuf>,
    /// Optional mock tags file, used only with `--mock`.
    pub mock_tags: Option<PathBuf>,
    /// `[[plc.X.rule]]` tables in file order.
    pub rules: Vec<Map<String, Json>>,
    /// `[[plc.X.group]]` tables: name, rate_ms, match.
    pub groups: Vec<Map<String, Json>>,
    /// `[plc.X.udt.UDT]` tables: member -> entry.
    pub udt: Map<String, Json>,
    /// `[plc.X.tags]`: tag path -> entry.
    pub tags: Map<String, Json>,
    /// The Modbus map file (required for `protocol = "modbus"`).
    pub map_file: Option<PathBuf>,
    /// `[plc.X.modbus]`: Modbus driver options.
    pub modbus: Map<String, Json>,
    /// `[plc.X.s7]`: classic S7 driver options and its `tags` table (name = address).
    pub s7: Map<String, Json>,
}

/// One `[token.NAME]` table.
#[derive(Clone, Debug, Default)]
pub struct TokenConfig {
    /// The table name, written to the audit log.
    pub name: String,
    /// The secret a client sends in `hello` or as a Bearer token.
    pub secret: String,
    /// Match patterns on qualified names this token may write.
    pub write: Vec<String>,
}

/// The `[opcua]` table: the OPC UA server, off without it.
#[derive(Clone, Debug, PartialEq)]
pub struct OpcuaConfig {
    /// Address the OPC UA server binds to (default: the server's `host`).
    pub host: String,
    /// Its port (default 4840).
    pub port: u16,
    /// Security policies offered: `"None"` and/or `"Basic256Sha256"` (Sign and SignAndEncrypt).
    pub security: Vec<String>,
    /// Anonymous sessions are allowed (they read, never write).
    pub anonymous: bool,
    /// Where trusted and rejected client certificates are kept.
    pub pki_dir: PathBuf,
    /// The server certificate (DER); a self-signed one is made on first start if it is missing.
    pub cert: PathBuf,
    /// Its private key (PEM).
    pub key: PathBuf,
    /// Trust every client certificate (else a new client's lands in `<pki_dir>/rejected` to be moved to
    /// `trusted`).
    pub trust_client_certs: bool,
}

/// The whole config.
#[derive(Clone, Debug)]
pub struct Config {
    /// Address the server binds to.
    pub host: String,
    /// Port the server binds to.
    pub port: u16,
    /// Poll period per PLC.
    pub cycle_ms: u64,
    /// JSON lines of every write attempt, None for none.
    pub audit_log: Option<PathBuf>,
    /// Each tier-2 tag is read about this often.
    pub tier2_period_s: f64,
    /// A tag leaving tier 1 stays at tier 2 this long.
    pub grace_s: f64,
    /// Learned page -> tags, None to keep them in memory only.
    pub pages_file: Option<PathBuf>,
    /// Read structs whole when that saves reads.
    pub planner: bool,
    /// Largest struct the planner reads whole.
    pub whole_max_bytes: u64,
    /// A pressed momentary tag with no hold this long is released.
    pub momentary_timeout_ms: u64,
    /// A WebSocket that sends no `hello` this long is closed.
    pub hello_timeout_ms: u64,
    /// A WebSocket the server hears nothing from (not even a pong to its pings) this long is closed.
    pub idle_timeout_ms: u64,
    /// A message the client does not take within this long closes its WebSocket.
    pub send_timeout_ms: u64,
    /// Most WebSockets open at once; more are refused with 503.
    pub max_sessions: usize,
    /// Most subscriptions per WebSocket.
    pub max_subs_per_session: usize,
    /// Most tags per subscription.
    pub max_tags_per_sub: usize,
    /// Most writes of one WebSocket queued to the PLCs at once; more are refused with `busy`.
    pub max_writes_per_session: usize,
    /// PEM certificate chain: with `tls_key`, the server serves HTTPS and `wss://`.
    pub tls_cert: Option<PathBuf>,
    /// PEM private key of `tls_cert`.
    pub tls_key: Option<PathBuf>,
    /// When set, `GET /stats` needs `Authorization: Bearer <stats_token>`.
    pub stats_token: Option<String>,
    /// The PLCs in file order.
    pub plcs: IndexMap<String, PlcConfig>,
    /// The tokens in file order.
    pub tokens: IndexMap<String, TokenConfig>,
    /// `[decorator.NAME]` tables.
    pub decorators: Map<String, Json>,
    /// `[opcua]`: the OPC UA server, None when off.
    pub opcua: Option<OpcuaConfig>,
    /// `[mqtt]`: publish tag values to an MQTT broker; None (no section) for none.
    pub mqtt: Option<MqttConfig>,
}

/// What the `[mqtt]` publisher sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MqttMode {
    /// Eclipse Sparkplug B: an edge node with a device per PLC.
    Sparkplug,
    /// Plain JSON: a retained topic per tag.
    Json,
}

/// The `[mqtt]` table.
#[derive(Clone, Debug)]
pub struct MqttConfig {
    /// The broker's host, from `broker = "mqtt://host:port"` (`mqtts://` for TLS).
    pub host: String,
    /// The broker's port (default 1883, 8883 for `mqtts://`).
    pub port: u16,
    /// `mqtts://`: TLS to the broker.
    pub tls: bool,
    /// PEM CA certificates the broker's certificate must chain to; None for the system's roots.
    pub ca_file: Option<PathBuf>,
    /// The MQTT client id (default: the edge node id, or `ciplink-server` in JSON mode).
    pub client_id: String,
    /// User name for the broker.
    pub username: Option<String>,
    /// Password for the broker.
    pub password: Option<String>,
    /// MQTT keep-alive in seconds.
    pub keep_alive_s: u64,
    /// QoS of data messages (DDATA, or the JSON values): 0 or 1.
    pub qos: u8,
    /// Sparkplug B (the default) or plain JSON.
    pub mode: MqttMode,
    /// Sparkplug group id.
    pub group_id: String,
    /// Sparkplug edge node id.
    pub edge_node_id: String,
    /// JSON mode: topics are `<topic_prefix>/<plc>/<tag>`.
    pub topic_prefix: String,
    /// The tags published, as (PLC, tag) in config order.
    pub tags: Vec<(String, String)>,
    /// Sparkplug DCMD writes go through with this token's write patterns; None turns DCMD off.
    pub write_token: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            host: "127.0.0.1".into(),
            port: 8765,
            cycle_ms: 250,
            audit_log: Some("audit.log".into()),
            tier2_period_s: 3.0,
            grace_s: 10.0,
            pages_file: Some("pages.json".into()),
            planner: true,
            whole_max_bytes: 1500,
            momentary_timeout_ms: 1000,
            hello_timeout_ms: 10_000,
            idle_timeout_ms: 60_000,
            send_timeout_ms: 10_000,
            max_sessions: 100,
            max_subs_per_session: 100,
            max_tags_per_sub: 10_000,
            max_writes_per_session: 32,
            tls_cert: None,
            tls_key: None,
            stats_token: None,
            plcs: IndexMap::new(),
            tokens: IndexMap::new(),
            decorators: Map::new(),
            opcua: None,
            mqtt: None,
        }
    }
}

impl Config {
    /// Splits `<plc>/<tag>` into (plc, tag); an unqualified name means the only PLC, if there is one.
    pub fn qualify<'a>(&'a self, name: &'a str) -> Result<(&'a str, &'a str), String> {
        let (plc, tag) = if let Some((plc, tag)) = crate::tagpath::QName::split(name) {
            if !self.plcs.contains_key(plc) {
                return Err(format!("unknown PLC {}", py_repr(plc)));
            }
            (plc, tag)
        } else if self.plcs.len() == 1 {
            (self.plcs.keys().next().map_or("", String::as_str), name)
        } else {
            return Err(format!(
                "tag {} must be qualified as <plc>/<tag>",
                py_repr(name)
            ));
        };
        if tag.is_empty() {
            return Err(format!("empty tag name in {}", py_repr(name)));
        }
        Ok((plc, tag))
    }
}

/// A string as Python's `repr()` shows it in error messages: in single quotes.
pub fn py_repr(s: &str) -> String {
    if s.contains('\'') && !s.contains('"') {
        format!("\"{s}\"")
    } else {
        format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
    }
}

/// Reads and checks a config file; errors name the file.
pub fn load_config(path: &Path) -> Result<Config, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let data: Json = toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let base = path.parent().unwrap_or(Path::new("."));
    parse_config(&data, base).map_err(|e| format!("{}: {e}", path.display()))
}

const TOP_KEYS: &[&str] = &["server", "plc", "token", "decorator", "opcua", "mqtt"];
const SERVER_KEYS: &[&str] = &[
    "host",
    "port",
    "cycle_ms",
    "audit_log",
    "tier2_period_s",
    "grace_s",
    "pages_file",
    "planner",
    "whole_max_bytes",
    "momentary_timeout_ms",
    "hello_timeout_ms",
    "idle_timeout_ms",
    "send_timeout_ms",
    "max_sessions",
    "max_subs_per_session",
    "max_tags_per_sub",
    "max_writes_per_session",
    "tls_cert",
    "tls_key",
    "stats_token",
];
const PLC_KEYS: &[&str] = &[
    "path",
    "protocol",
    "tls_fingerprint",
    "tag_cache_file",
    "mock_tags",
    "rule",
    "group",
    "udt",
    "tags",
    "map_file",
    "modbus",
    "s7",
];
const TOKEN_KEYS: &[&str] = &["secret", "write"];
const OPCUA_KEYS: &[&str] = &[
    "host",
    "port",
    "security",
    "anonymous",
    "pki_dir",
    "cert",
    "key",
    "trust_client_certs",
];
const MQTT_KEYS: &[&str] = &[
    "broker",
    "ca_file",
    "client_id",
    "username",
    "password",
    "keep_alive_s",
    "qos",
    "mode",
    "group_id",
    "edge_node_id",
    "topic_prefix",
    "tags",
    "write_token",
];

/// An error naming the first key of `table` not in `known`; `where_` is the table's name with its dot.
fn known_keys(table: &Map<String, Json>, known: &[&str], where_: &str) -> Result<(), String> {
    match table.keys().find(|k| !known.contains(&k.as_str())) {
        Some(key) => Err(format!("unknown key {where_}{key}")),
        None => Ok(()),
    }
}

/// Builds a Config from the parsed TOML; relative file paths are relative to `base_dir`.
pub fn parse_config(data: &Json, base_dir: &Path) -> Result<Config, String> {
    let resolve = |value: Option<&Json>| -> Option<PathBuf> {
        match value.and_then(Json::as_str) {
            Some(s) if !s.is_empty() => Some(base_dir.join(s)),
            _ => None,
        }
    };
    let empty = Map::new();
    if let Some(top) = data.as_object() {
        known_keys(top, TOP_KEYS, "")?;
    }
    let server = data
        .get("server")
        .and_then(Json::as_object)
        .unwrap_or(&empty);
    known_keys(server, SERVER_KEYS, "server.")?;
    let defaults = Config::default();
    let int = |key: &str, default: u64| -> Result<u64, String> {
        match server.get(key) {
            None => Ok(default),
            Some(v) => v
                .as_u64()
                .ok_or_else(|| format!("server.{key} must be a non-negative integer")),
        }
    };
    let positive = |key: &str, default: u64| -> Result<u64, String> {
        match int(key, default)? {
            0 => Err(format!("server.{key} must be > 0")),
            n => Ok(n),
        }
    };
    let count = |key: &str, default: usize| -> Result<usize, String> {
        usize::try_from(positive(key, default as u64)?)
            .map_err(|_| format!("server.{key} is out of range"))
    };
    let float = |key: &str, default: f64| -> Result<f64, String> {
        match server.get(key) {
            None => Ok(default),
            Some(v) => v
                .as_f64()
                .ok_or_else(|| format!("server.{key} must be a number")),
        }
    };
    let audit_default = Json::String("audit.log".into());
    let pages_default = Json::String("pages.json".into());
    let stats_token = match server.get("stats_token") {
        None => None,
        Some(Json::String(t)) if !t.is_empty() => Some(t.clone()),
        Some(_) => return Err("server.stats_token must be a non-empty string".into()),
    };
    let mut config = Config {
        host: server
            .get("host")
            .and_then(Json::as_str)
            .unwrap_or(&defaults.host)
            .to_owned(),
        port: u16::try_from(int("port", 8765)?).map_err(|_| "server.port is out of range")?,
        cycle_ms: positive("cycle_ms", defaults.cycle_ms)?,
        audit_log: resolve(Some(server.get("audit_log").unwrap_or(&audit_default))),
        tier2_period_s: float("tier2_period_s", defaults.tier2_period_s)?,
        grace_s: float("grace_s", defaults.grace_s)?,
        pages_file: resolve(Some(server.get("pages_file").unwrap_or(&pages_default))),
        planner: server
            .get("planner")
            .and_then(Json::as_bool)
            .unwrap_or(true),
        whole_max_bytes: int("whole_max_bytes", defaults.whole_max_bytes)?,
        momentary_timeout_ms: positive("momentary_timeout_ms", defaults.momentary_timeout_ms)?,
        hello_timeout_ms: positive("hello_timeout_ms", defaults.hello_timeout_ms)?,
        idle_timeout_ms: positive("idle_timeout_ms", defaults.idle_timeout_ms)?,
        send_timeout_ms: positive("send_timeout_ms", defaults.send_timeout_ms)?,
        max_sessions: count("max_sessions", defaults.max_sessions)?,
        max_subs_per_session: count("max_subs_per_session", defaults.max_subs_per_session)?,
        max_tags_per_sub: count("max_tags_per_sub", defaults.max_tags_per_sub)?,
        max_writes_per_session: count("max_writes_per_session", defaults.max_writes_per_session)?,
        tls_cert: resolve(server.get("tls_cert")),
        tls_key: resolve(server.get("tls_key")),
        stats_token,
        decorators: object(data.get("decorator"), "decorator")?,
        ..defaults
    };
    if config.grace_s.is_nan() || config.grace_s < 0.0 {
        return Err("server.grace_s must be >= 0".into());
    }
    if config.tls_cert.is_some() != config.tls_key.is_some() {
        return Err("server.tls_cert and server.tls_key go together".into());
    }
    if let Some(table) = data.get("opcua") {
        config.opcua = Some(parse_opcua(table, base_dir, &config.host)?);
    }
    for (name, plc) in object(data.get("plc"), "plc")? {
        let where_ = format!("plc.{name}");
        let plc = plc
            .as_object()
            .ok_or_else(|| format!("{where_} must be a table"))?;
        known_keys(plc, PLC_KEYS, &format!("{where_}."))?;
        let path = plc
            .get("path")
            .and_then(Json::as_str)
            .ok_or_else(|| format!("{where_} needs a path"))?;
        let list = |key: &str| -> Result<Vec<Map<String, Json>>, String> {
            match plc.get(key) {
                None => Ok(Vec::new()),
                Some(Json::Array(items)) => items
                    .iter()
                    .map(|t| {
                        t.as_object()
                            .cloned()
                            .ok_or_else(|| format!("{where_}.{key} entries must be tables"))
                    })
                    .collect(),
                Some(_) => Err(format!("{where_}.{key} must be an array of tables")),
            }
        };
        let protocol = plc
            .get("protocol")
            .and_then(Json::as_str)
            .unwrap_or("logix");
        if !matches!(protocol, "logix" | "modbus" | "s7plus" | "s7") {
            return Err(format!(
                "{where_}.protocol must be \"logix\", \"modbus\", \"s7plus\" or \"s7\", not {protocol:?}"
            ));
        }
        let cfg = PlcConfig {
            name: name.clone(),
            path: path.to_owned(),
            protocol: protocol.to_owned(),
            tls_fingerprint: plc
                .get("tls_fingerprint")
                .and_then(Json::as_str)
                .map(str::to_owned),
            tag_cache_file: resolve(plc.get("tag_cache_file")),
            mock_tags: resolve(plc.get("mock_tags")),
            rules: list("rule")?,
            groups: list("group")?,
            udt: object(plc.get("udt"), &format!("{where_}.udt"))?,
            tags: object(plc.get("tags"), &format!("{where_}.tags"))?,
            map_file: resolve(plc.get("map_file")),
            modbus: object(plc.get("modbus"), &format!("{where_}.modbus"))?,
            s7: object(plc.get("s7"), &format!("{where_}.s7"))?,
        };
        if cfg.protocol == "modbus" && cfg.map_file.is_none() {
            return Err(format!("{where_} needs a map_file (protocol = \"modbus\")"));
        }
        // another driver's key would be silently ignored on the S7 drivers (no cache file written, no tags named)
        let foreign: &[&str] = match cfg.protocol.as_str() {
            "s7plus" => &["tag_cache_file", "map_file", "modbus", "s7"],
            "s7" => &["tag_cache_file", "map_file", "modbus", "tls_fingerprint"],
            _ => &[],
        };
        if let Some(key) = foreign.iter().find(|k| plc.contains_key(**k)) {
            return Err(format!(
                "{where_}.{key} is not used with protocol = {:?}",
                cfg.protocol
            ));
        }
        // the driver tables, path and pin, checked now so a bad value stops the start instead of failing each connect
        match cfg.protocol.as_str() {
            "modbus" => {
                crate::modbus::check(&cfg.modbus).map_err(|e| format!("{where_}.modbus: {e}"))?
            }
            "s7" => {
                crate::s7_plc::options(&cfg.s7).map_err(|e| format!("{where_}.s7: {e}"))?;
                crate::s7_plc::S7Plc::new(&cfg).map_err(|e| format!("{where_}: {e}"))?;
            }
            "s7plus" => {
                crate::s7plus_plc::S7PlusPlc::new(&cfg).map_err(|e| format!("{where_}: {e}"))?;
            }
            _ => {}
        }
        // unknown decorators, bad entries
        Resolver::new(
            &config.decorators,
            &cfg.udt,
            &cfg.tags,
            Vec::new(),
            Vec::new(),
            &where_,
        )?;
        for group in &cfg.groups {
            let rate_ok = group
                .get("rate_ms")
                .is_some_and(|r| r.as_u64().is_some_and(|r| r > 0));
            if !rate_ok || !group.contains_key("name") {
                return Err(format!(
                    "{where_}.group needs a name and an integer rate_ms > 0: {}",
                    Json::Object(group.clone())
                ));
            }
        }
        config.plcs.insert(name.clone(), cfg);
    }
    for (name, token) in object(data.get("token"), "token")? {
        let token = token
            .as_object()
            .ok_or_else(|| format!("token.{name} must be a table"))?;
        known_keys(token, TOKEN_KEYS, &format!("token.{name}."))?;
        let secret = token
            .get("secret")
            .and_then(Json::as_str)
            .ok_or_else(|| format!("token.{name} needs a secret"))?;
        if secret.is_empty() {
            return Err(format!("token.{name}.secret must not be empty"));
        }
        if let Some(other) = config.tokens.values().find(|t| t.secret == secret) {
            return Err(format!(
                "token.{name} has the same secret as token.{}",
                other.name
            ));
        }
        let write = match token.get("write") {
            None => Vec::new(),
            Some(Json::Array(items)) => items
                .iter()
                .map(|p| {
                    p.as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| format!("token.{name}.write must be a list of strings"))
                })
                .collect::<Result<_, _>>()?,
            Some(Json::String(p)) => vec![p.clone()],
            Some(_) => return Err(format!("token.{name}.write must be a list of strings")),
        };
        config.tokens.insert(
            name.clone(),
            TokenConfig {
                name: name.clone(),
                secret: secret.to_owned(),
                write,
            },
        );
    }
    if let Some(mqtt) = data.get("mqtt") {
        config.mqtt = Some(parse_mqtt(mqtt, &config, &resolve)?);
    }
    Ok(config)
}

/// The `[opcua]` table; paths are made absolute (the OPC UA stack resolves them against its pki dir).
fn parse_opcua(table: &Json, base_dir: &Path, host: &str) -> Result<OpcuaConfig, String> {
    let table = table.as_object().ok_or("opcua must be a table")?;
    known_keys(table, OPCUA_KEYS, "opcua.")?;
    let path = |key: &str, default: &str| -> Result<PathBuf, String> {
        let value = match table.get(key) {
            None => default,
            Some(Json::String(s)) if !s.is_empty() => s.as_str(),
            Some(_) => return Err(format!("opcua.{key} must be a path")),
        };
        std::path::absolute(base_dir.join(value)).map_err(|e| format!("opcua.{key}: {e}"))
    };
    let flag = |key: &str| -> Result<bool, String> {
        match table.get(key) {
            None => Ok(false),
            Some(v) => v
                .as_bool()
                .ok_or_else(|| format!("opcua.{key} must be true or false")),
        }
    };
    let port = match table.get("port") {
        None => 4840,
        Some(v) => v
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())
            .ok_or("opcua.port must be a port number")?,
    };
    let security = match table.get("security") {
        None => vec!["Basic256Sha256".to_owned()],
        Some(Json::Array(items)) if !items.is_empty() => items
            .iter()
            .map(|p| match p.as_str() {
                Some(p @ ("None" | "Basic256Sha256")) => Ok(p.to_owned()),
                _ => Err(format!(
                    "opcua.security entries must be \"None\" or \"Basic256Sha256\", not {p}"
                )),
            })
            .collect::<Result<_, _>>()?,
        Some(_) => return Err("opcua.security must be a non-empty list".into()),
    };
    if table.contains_key("cert") != table.contains_key("key") {
        return Err("opcua.cert and opcua.key go together".into());
    }
    let pki_dir = path("pki_dir", "opcua-pki")?;
    let (cert, key) = if table.contains_key("cert") {
        (path("cert", "")?, path("key", "")?)
    } else {
        (
            pki_dir.join("own").join("cert.der"),
            pki_dir.join("private").join("private.pem"),
        )
    };
    Ok(OpcuaConfig {
        host: match table.get("host") {
            None => host.to_owned(),
            Some(Json::String(h)) if !h.is_empty() => h.clone(),
            Some(_) => return Err("opcua.host must be a non-empty string".into()),
        },
        port,
        security,
        anonymous: flag("anonymous")?,
        pki_dir,
        cert,
        key,
        trust_client_certs: flag("trust_client_certs")?,
    })
}

/// The `[mqtt]` table; tag names are checked against the PLCs and `write_token` against the tokens.
fn parse_mqtt(
    data: &Json,
    config: &Config,
    resolve: &dyn Fn(Option<&Json>) -> Option<PathBuf>,
) -> Result<MqttConfig, String> {
    let table = data.as_object().ok_or("mqtt must be a table")?;
    known_keys(table, MQTT_KEYS, "mqtt.")?;
    let text = |key: &str| -> Result<Option<String>, String> {
        match table.get(key) {
            None => Ok(None),
            Some(Json::String(s)) if !s.is_empty() => Ok(Some(s.clone())),
            Some(_) => Err(format!("mqtt.{key} must be a non-empty string")),
        }
    };
    let broker = text("broker")?.ok_or("mqtt needs a broker, e.g. \"mqtt://192.0.2.10:1883\"")?;
    let (tls, rest) = if let Some(rest) = broker.strip_prefix("mqtts://") {
        (true, rest)
    } else if let Some(rest) = broker.strip_prefix("mqtt://") {
        (false, rest)
    } else {
        return Err("mqtt.broker must start with mqtt:// or mqtts://".into());
    };
    let rest = rest.trim_end_matches('/');
    let (host, port) = match rest.rsplit_once(':') {
        Some((host, port)) => (
            host,
            port.parse::<u16>()
                .map_err(|_| format!("mqtt.broker has a bad port: {broker}"))?,
        ),
        None => (rest, if tls { 8883 } else { 1883 }),
    };
    let mode = match text("mode")?.as_deref() {
        None | Some("sparkplug") => MqttMode::Sparkplug,
        Some("json") => MqttMode::Json,
        Some(other) => {
            return Err(format!(
                "mqtt.mode must be \"sparkplug\" or \"json\", not {other:?}"
            ));
        }
    };
    let (group_id, edge_node_id) = match mode {
        MqttMode::Sparkplug => (
            text("group_id")?.ok_or("mqtt needs a group_id (Sparkplug)")?,
            text("edge_node_id")?.ok_or("mqtt needs an edge_node_id (Sparkplug)")?,
        ),
        MqttMode::Json => (String::new(), String::new()),
    };
    // Sparkplug forbids '/', '+' and '#' in the ids; '+' and '#' are wildcards, never in a published topic
    for (key, value, forbidden) in [
        ("group_id", &group_id, "/+#"),
        ("edge_node_id", &edge_node_id, "/+#"),
    ] {
        if value.contains(|c| forbidden.contains(c)) {
            return Err(format!("mqtt.{key} must not contain any of {forbidden}"));
        }
    }
    let topic_prefix = text("topic_prefix")?.unwrap_or_else(|| "ciplink".into());
    if topic_prefix.contains(['+', '#']) {
        return Err("mqtt.topic_prefix must not contain + or #".into());
    }
    let qos = match table.get("qos").map(Json::as_u64) {
        None => 0,
        Some(Some(q @ (0 | 1))) => q as u8,
        Some(_) => return Err("mqtt.qos must be 0 or 1".into()),
    };
    if qos == 1 && mode == MqttMode::Sparkplug {
        return Err("mqtt.qos = 1 needs mode = \"json\" (Sparkplug B sends DDATA at QoS 0)".into());
    }
    let keep_alive_s = match table.get("keep_alive_s").map(Json::as_u64) {
        None => 30,
        Some(Some(s)) if s > 0 => s,
        Some(_) => return Err("mqtt.keep_alive_s must be an integer > 0".into()),
    };
    let names: Vec<&str> = match table.get("tags") {
        Some(Json::Array(items)) => items
            .iter()
            .map(|t| t.as_str().ok_or("mqtt.tags must be a list of tag names"))
            .collect::<Result<_, _>>()?,
        _ => return Err("mqtt needs tags, a list of tag names".into()),
    };
    if names.len() > config.max_tags_per_sub {
        return Err(format!(
            "mqtt.tags: {} tags, more than server.max_tags_per_sub ({})",
            names.len(),
            config.max_tags_per_sub
        ));
    }
    let mut tags: Vec<(String, String)> = Vec::new();
    for name in names {
        let (plc, tag) = config
            .qualify(name)
            .map_err(|e| format!("mqtt.tags: {e}"))?;
        let pair = (plc.to_owned(), tag.to_owned());
        if !tags.contains(&pair) {
            tags.push(pair);
        }
    }
    let write_token = text("write_token")?;
    if let Some(token) = &write_token
        && !config.tokens.contains_key(token)
    {
        return Err(format!("mqtt.write_token: no [token.{token}]"));
    }
    let client_id = text("client_id")?.unwrap_or_else(|| match mode {
        MqttMode::Sparkplug => edge_node_id.clone(),
        MqttMode::Json => "ciplink-server".into(),
    });
    Ok(MqttConfig {
        host: host.to_owned(),
        port,
        tls,
        ca_file: resolve(table.get("ca_file")),
        client_id,
        username: text("username")?,
        password: text("password")?,
        keep_alive_s,
        qos,
        mode,
        group_id,
        edge_node_id,
        topic_prefix,
        tags,
        write_token,
    })
}

fn object(value: Option<&Json>, what: &str) -> Result<Map<String, Json>, String> {
    match value {
        None => Ok(Map::new()),
        Some(Json::Object(map)) => Ok(map.clone()),
        Some(_) => Err(format!("{what} must be a table")),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Config, String> {
        parse_config(
            &toml::from_str(text).map_err(|e| e.to_string())?,
            Path::new("base"),
        )
    }

    #[test]
    fn protocol_and_tls_pin() {
        let pin = ["AB"; 32].join(":");
        let config = parse(&format!(
            "[plc.A]\npath = \"1.2.3.4\"\n[plc.B]\nprotocol = \"s7plus\"\npath = \"1.2.3.5\"\n\
             tls_fingerprint = \"{pin}\"\n"
        ))
        .unwrap();
        assert_eq!(config.plcs["A"].protocol, "logix");
        assert_eq!(config.plcs["A"].tls_fingerprint, None);
        assert_eq!(config.plcs["B"].protocol, "s7plus");
        assert_eq!(
            config.plcs["B"].tls_fingerprint.as_deref(),
            Some(pin.as_str())
        );
        let err = parse("[plc.A]\npath = \"x\"\nprotocol = \"profinet\"\n").unwrap_err();
        assert!(err.contains("plc.A.protocol"), "{err}");
    }

    #[test]
    fn s7_paths_pins_and_other_drivers_keys_stop_the_start() {
        let s7plus = |extra: &str| {
            parse(&format!(
                "[plc.A]\nprotocol = \"s7plus\"\npath = \"1.2.3.5\"\n{extra}"
            ))
            .err()
            .unwrap_or_default()
        };
        assert_eq!(s7plus(""), "");
        let err = s7plus("tls_fingerprint = \"zz\"\n");
        assert!(
            err.starts_with("plc.A: ") && err.contains("tls_fingerprint"),
            "{err}"
        );
        let err =
            parse("[plc.A]\nprotocol = \"s7plus\"\npath = \"not a host:99999\"\n").unwrap_err();
        assert!(err.starts_with("plc.A: ") && err.contains("path"), "{err}");
        for (extra, key) in [
            ("tag_cache_file = \"c.json\"\n", "tag_cache_file"),
            ("map_file = \"m.csv\"\n", "map_file"),
            ("[plc.A.s7.tags]\nX = \"MW0\"\n", "s7"),
        ] {
            assert_eq!(
                s7plus(extra),
                format!("plc.A.{key} is not used with protocol = \"s7plus\""),
                "{extra}"
            );
        }
        let err = parse("[plc.A]\nprotocol = \"s7\"\npath = \"1.2.3.5:99999\"\n").unwrap_err();
        assert!(err.starts_with("plc.A: "), "{err}");
        let err = parse("[plc.A]\nprotocol = \"s7\"\npath = \"x\"\ntls_fingerprint = \"AB\"\n")
            .unwrap_err();
        assert!(err.contains("plc.A.tls_fingerprint is not used"), "{err}");
    }

    #[test]
    fn defaults_and_relative_paths() {
        let config = parse("[plc.P]\npath = \"1.2.3.4\"\nmock_tags = \"m.json\"\n").unwrap();
        assert_eq!(config.port, 8765);
        assert_eq!(config.cycle_ms, 250);
        assert_eq!(config.audit_log, Some(Path::new("base").join("audit.log")));
        assert_eq!(
            config.pages_file,
            Some(Path::new("base").join("pages.json"))
        );
        assert_eq!(
            config.plcs["P"].mock_tags,
            Some(Path::new("base").join("m.json"))
        );
        assert_eq!(config.plcs["P"].tag_cache_file, None);
    }

    #[test]
    fn empty_paths_turn_files_off() {
        let config = parse("[server]\naudit_log = \"\"\npages_file = \"\"\n").unwrap();
        assert_eq!(config.audit_log, None);
        assert_eq!(config.pages_file, None);
    }

    #[test]
    fn qualify_names() {
        let config = parse("[plc.P]\npath = \"x\"\n").unwrap();
        assert_eq!(config.qualify("Tag").unwrap(), ("P", "Tag"));
        assert_eq!(config.qualify("P/Tag").unwrap(), ("P", "Tag"));
        assert_eq!(config.qualify("Q/Tag").unwrap_err(), "unknown PLC 'Q'");
        assert_eq!(config.qualify("P/").unwrap_err(), "empty tag name in 'P/'");
        let two = parse("[plc.P]\npath = \"x\"\n[plc.Q]\npath = \"y\"\n").unwrap();
        assert_eq!(
            two.qualify("Tag").unwrap_err(),
            "tag 'Tag' must be qualified as <plc>/<tag>"
        );
    }

    #[test]
    fn bad_groups_and_decorators_are_errors() {
        let bad_group =
            "[plc.P]\npath = \"x\"\n[[plc.P.group]]\nname = \"g\"\nrate_ms = 0\nmatch = \"A\"\n";
        assert!(parse(bad_group).unwrap_err().contains("rate_ms > 0"));
        let unknown = "[plc.P]\npath = \"x\"\n[plc.P.tags]\nA = \"nope\"\n";
        assert_eq!(
            parse(unknown).unwrap_err(),
            "plc.P.tags.A: unknown decorator 'nope'"
        );
    }

    #[test]
    fn opcua() {
        assert_eq!(parse("").unwrap().opcua, None);
        let opcua = parse("[opcua]\n").unwrap().opcua.unwrap();
        let pki = std::path::absolute("base/opcua-pki").unwrap();
        assert_eq!(
            opcua,
            OpcuaConfig {
                host: "127.0.0.1".into(),
                port: 4840,
                security: vec!["Basic256Sha256".into()],
                anonymous: false,
                cert: pki.join("own").join("cert.der"),
                key: pki.join("private").join("private.pem"),
                pki_dir: pki,
                trust_client_certs: false,
            }
        );
        let err = |text: &str| parse(text).unwrap_err();
        assert_eq!(
            err("[opcua]\nsecurity = [\"Basic128\"]\n"),
            "opcua.security entries must be \"None\" or \"Basic256Sha256\", not \"Basic128\""
        );
        assert_eq!(
            err("[opcua]\ncert = \"c.der\"\n"),
            "opcua.cert and opcua.key go together"
        );
        assert_eq!(err("[opcua]\nprot = 1\n"), "unknown key opcua.prot");
    }

    #[test]
    fn tokens() {
        let config =
            parse("[token.hmi]\nsecret = \"s\"\nwrite = [\"P/A*\"]\n[token.v]\nsecret = \"t\"\n")
                .unwrap();
        assert_eq!(config.tokens["hmi"].write, vec!["P/A*"]);
        assert!(config.tokens["v"].write.is_empty());
    }

    #[test]
    fn unknown_keys_are_errors() {
        for (text, key) in [
            ("[server]\nprot = 1\n", "server.prot"),
            (
                "[plc.P]\npath = \"x\"\nmock_tag = \"m.json\"\n",
                "plc.P.mock_tag",
            ),
            (
                "[token.t]\nsecret = \"s\"\nwrites = [\"*\"]\n",
                "token.t.writes",
            ),
            ("[plcs.P]\npath = \"x\"\n", "plcs"),
        ] {
            assert_eq!(parse(text).unwrap_err(), format!("unknown key {key}"));
        }
    }

    #[test]
    fn bad_secrets_and_timings_are_errors() {
        let err = |text: &str| parse(text).unwrap_err();
        assert_eq!(
            err("[token.t]\nsecret = \"\"\n"),
            "token.t.secret must not be empty"
        );
        assert_eq!(
            err("[token.a]\nsecret = \"s\"\n[token.b]\nsecret = \"s\"\n"),
            "token.b has the same secret as token.a"
        );
        for key in [
            "momentary_timeout_ms",
            "cycle_ms",
            "hello_timeout_ms",
            "idle_timeout_ms",
            "send_timeout_ms",
            "max_sessions",
            "max_subs_per_session",
            "max_tags_per_sub",
            "max_writes_per_session",
        ] {
            assert_eq!(
                err(&format!("[server]\n{key} = 0\n")),
                format!("server.{key} must be > 0")
            );
        }
        assert_eq!(
            err("[server]\ngrace_s = -1\n"),
            "server.grace_s must be >= 0"
        );
        assert_eq!(
            err("[server]\ntls_cert = \"c.pem\"\n"),
            "server.tls_cert and server.tls_key go together"
        );
        assert_eq!(
            err("[server]\nstats_token = \"\"\n"),
            "server.stats_token must be a non-empty string"
        );
    }

    #[test]
    fn limits_tls_and_stats_token() {
        let config = parse("").unwrap();
        assert_eq!(
            (
                config.hello_timeout_ms,
                config.idle_timeout_ms,
                config.send_timeout_ms
            ),
            (10_000, 60_000, 10_000)
        );
        assert_eq!(
            (
                config.max_sessions,
                config.max_subs_per_session,
                config.max_tags_per_sub,
                config.max_writes_per_session
            ),
            (100, 100, 10_000, 32)
        );
        assert_eq!((config.tls_cert, config.stats_token), (None, None));
        let config = parse(
            "[server]\ntls_cert = \"c.pem\"\ntls_key = \"k.pem\"\nstats_token = \"st\"\nmax_sessions = 2\n",
        )
        .unwrap();
        assert_eq!(config.tls_cert, Some(Path::new("base").join("c.pem")));
        assert_eq!(config.tls_key, Some(Path::new("base").join("k.pem")));
        assert_eq!(config.stats_token.as_deref(), Some("st"));
        assert_eq!(config.max_sessions, 2);
    }

    #[test]
    fn mqtt_section() {
        let plc = "[plc.P]
path = \"x\"
[token.t]
secret = \"s\"
";
        assert!(parse(plc).unwrap().mqtt.is_none());
        let config = parse(&format!(
            "{plc}[mqtt]
broker = \"mqtt://192.0.2.10\"
group_id = \"G\"
edge_node_id = \"N\"
             tags = [\"Speed\", \"P/Count\", \"Speed\"]
"
        ))
        .unwrap();
        let mqtt = config.mqtt.unwrap();
        assert_eq!(
            (mqtt.host.as_str(), mqtt.port, mqtt.tls),
            ("192.0.2.10", 1883, false)
        );
        assert_eq!(
            (mqtt.client_id.as_str(), mqtt.qos, mqtt.keep_alive_s),
            ("N", 0, 30)
        );
        assert_eq!(mqtt.mode, MqttMode::Sparkplug);
        assert_eq!(
            mqtt.tags,
            [
                ("P".to_owned(), "Speed".to_owned()),
                ("P".to_owned(), "Count".to_owned())
            ]
        );
        assert_eq!(mqtt.write_token, None);
        let config = parse(&format!(
            "{plc}[mqtt]
broker = \"mqtts://broker.example:9883\"
mode = \"json\"
tags = [\"A\"]
             ca_file = \"ca.pem\"
qos = 1
write_token = \"t\"
username = \"u\"
password = \"p\"
"
        ))
        .unwrap();
        let mqtt = config.mqtt.unwrap();
        assert_eq!(
            (mqtt.host.as_str(), mqtt.port, mqtt.tls),
            ("broker.example", 9883, true)
        );
        assert_eq!(mqtt.ca_file, Some(Path::new("base").join("ca.pem")));
        assert_eq!((mqtt.mode, mqtt.qos), (MqttMode::Json, 1));
        assert_eq!(
            (mqtt.client_id.as_str(), mqtt.topic_prefix.as_str()),
            ("ciplink-server", "ciplink")
        );
        assert_eq!(mqtt.username.as_deref(), Some("u"));
        let err = |mqtt: &str| {
            parse(&format!(
                "{plc}[mqtt]
{mqtt}"
            ))
            .unwrap_err()
        };
        let ok = "broker = \"mqtt://h\"
group_id = \"G\"
edge_node_id = \"N\"
";
        assert_eq!(
            err(&format!(
                "{ok}tags = []
port = 1
"
            )),
            "unknown key mqtt.port"
        );
        assert!(
            err("tags = []
")
            .contains("needs a broker")
        );
        assert!(
            err("broker = \"tcp://h\"
tags = []
")
            .contains("mqtt:// or mqtts://")
        );
        assert!(
            err("broker = \"mqtt://h\"
tags = []
")
            .contains("group_id")
        );
        assert!(err(ok).contains("needs tags"));
        assert!(
            err(&format!(
                "{ok}tags = [\"Q/A\"]
"
            ))
            .contains("unknown PLC 'Q'")
        );
        assert!(
            err(&format!(
                "{ok}tags = []
qos = 2
"
            ))
            .contains("0 or 1")
        );
        assert!(
            err(&format!(
                "{ok}tags = []
qos = 1
"
            ))
            .contains("mode = \"json\"")
        );
        let few = parse(&format!(
            "[server]
max_tags_per_sub = 1
{plc}[mqtt]
{ok}tags = [\"A\", \"B\"]
"
        ))
        .unwrap_err();
        assert!(
            few.contains("more than server.max_tags_per_sub (1)"),
            "{few}"
        );
        assert!(
            err(&format!(
                "{ok}tags = []
write_token = \"x\"
"
            ))
            .contains("no [token.x]")
        );
        assert!(
            err(&format!(
                "{ok}tags = []
mode = \"xml\"
"
            ))
            .contains("mqtt.mode")
        );
        assert!(
            err("broker = \"mqtt://h\"
group_id = \"Site/A\"
edge_node_id = \"N\"
tags = []
")
            .contains("mqtt.group_id must not contain")
        );
        assert!(
            err("broker = \"mqtt://h\"
group_id = \"G\"
edge_node_id = \"N#\"
tags = []
")
            .contains("mqtt.edge_node_id")
        );
        assert!(
            err("broker = \"mqtt://h\"
mode = \"json\"
topic_prefix = \"a/+\"
tags = []
")
            .contains("mqtt.topic_prefix")
        );
    }

    // ---- ports of ciplink-tagserver's tests/test_config_values.py

    #[test]
    fn load_config_file() {
        let dir = crate::testing::TempDir::new();
        let path = dir.path().join("tagserver.toml");
        std::fs::write(
            &path,
            r#"
[server]
host = "0.0.0.0"
port = 9000
cycle_ms = 100

[plc.PLC1]
path = "10.0.0.1"
tag_cache_file = "cache/PLC1.json"

[plc.Other]
path = "10.0.0.2/1/3"

[[plc.PLC1.rule]]
match = "Bench.SpeedSP"
writable = true
max = 1800

[[plc.PLC1.rule]]
match = ["Bench.Speed", "Bench.Rpm"]
deadband = 0.5

[[plc.PLC1.group]]
name = "fast"
rate_ms = 50
match = ["Bench.Axis.*"]

[token.hmi1]
secret = "change-me"
write = ["PLC1/Line1.*.SpeedSP"]

[token.viewer]
secret = "v"
"#,
        )
        .unwrap();
        let config = load_config(&path).unwrap();
        assert_eq!(
            (config.host.as_str(), config.port, config.cycle_ms),
            ("0.0.0.0", 9000, 100)
        );
        assert_eq!(config.audit_log, Some(dir.path().join("audit.log")));
        assert_eq!(config.plcs["PLC1"].path, "10.0.0.1");
        assert_eq!(
            config.plcs["PLC1"].tag_cache_file,
            Some(dir.path().join("cache/PLC1.json"))
        );
        assert_eq!(config.plcs["Other"].tag_cache_file, None);
        assert_eq!(config.tokens["hmi1"].write, ["PLC1/Line1.*.SpeedSP"]);
        assert!(config.tokens["viewer"].write.is_empty());
        let rows = |tables: &[Map<String, Json>]| -> Vec<Json> {
            tables.iter().cloned().map(Json::Object).collect()
        };
        assert_eq!(
            rows(&config.plcs["PLC1"].rules),
            [
                serde_json::json!({"match": "Bench.SpeedSP", "writable": true, "max": 1800}),
                serde_json::json!({"match": ["Bench.Speed", "Bench.Rpm"], "deadband": 0.5}),
            ]
        );
        assert_eq!(
            rows(&config.plcs["PLC1"].groups),
            [serde_json::json!({"name": "fast", "rate_ms": 50, "match": ["Bench.Axis.*"]})]
        );
        assert!(config.plcs["Other"].rules.is_empty() && config.plcs["Other"].groups.is_empty());
        assert_eq!(config.momentary_timeout_ms, 1000);
    }

    #[test]
    fn bad_group() {
        for group in [
            serde_json::json!({"name": "g", "rate_ms": 0}),
            serde_json::json!({"name": "g", "rate_ms": 1.5}),
            serde_json::json!({"rate_ms": 10}),
        ] {
            let data = serde_json::json!({"plc": {"A": {"path": "x", "group": [group]}}});
            assert!(
                parse_config(&data, Path::new("."))
                    .unwrap_err()
                    .contains("rate_ms")
            );
        }
    }

    #[test]
    fn defaults() {
        let config = parse_config(
            &serde_json::json!({"plc": {"A": {"path": "1.2.3.4"}}}),
            Path::new("."),
        )
        .unwrap();
        assert_eq!(
            (config.host.as_str(), config.port, config.cycle_ms),
            ("127.0.0.1", 8765, 250)
        );
        assert!(config.tokens.is_empty());
        let config = parse_config(
            &serde_json::json!({"server": {"momentary_timeout_ms": 300}}),
            Path::new("."),
        )
        .unwrap();
        assert_eq!(config.momentary_timeout_ms, 300);
    }

    #[test]
    fn qualify_one_plc() {
        let config = parse("[plc.A]\npath = \"x\"\n").unwrap();
        assert_eq!(config.qualify("Speed").unwrap(), ("A", "Speed"));
        assert_eq!(
            config.qualify("A/Program:Main.Speed").unwrap(),
            ("A", "Program:Main.Speed")
        );
        assert!(config.qualify("B/Speed").is_err());
    }

    #[test]
    fn qualify_several_plcs() {
        let config = parse("[plc.A]\npath = \"x\"\n[plc.B]\npath = \"y\"\n").unwrap();
        assert_eq!(config.qualify("B/Speed").unwrap(), ("B", "Speed"));
        assert!(config.qualify("Speed").unwrap_err().contains("qualified"));
        assert!(config.qualify("A/").is_err());
    }
}
