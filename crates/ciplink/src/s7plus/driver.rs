//! The S7comm-plus protocol state on the session core (`S7Plus`) and the public driver (`S7PlusDriver`).

use crate::CommKind;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use indexmap::IndexMap;

use super::browse::{self, Address, SymbolTree};
use super::codec::{Cursor, Payload, Scalar, Struct, WireValue};
use super::link::Link;
use super::pdu::{Explore, ItemAddress, error_code, ids};
use super::tls::{self, Fingerprint, SeenFingerprint};
use super::types::{CpuInfo, S7Symbol, S7Tag, S7Type, sdt};
use super::values;
use crate::cip::TagResult;
use crate::session::{Protocol, Session, SessionOptions, Traffic};
use crate::{Error, ErrorKind, Result, TagError, Value};

/// The S7comm-plus port.
pub const DEFAULT_PORT: u16 = 102;
/// Items per request when the system limits cannot be read (the value of every CPU seen).
const DEFAULT_LIMIT: usize = 100;
/// Encoded bytes of one write request at most (one frame holds 65,535).
const MAX_WRITE_BYTES: usize = 60_000;
/// At most one browse caused by item errors per this long (a browse of a mid-size program takes seconds).
const ERROR_BROWSE_INTERVAL: Duration = Duration::from_secs(60);
/// Resolved names kept at most; the cache starts over when full. Well above a large program's symbol count (about
/// 20,000), so a client polling every symbol still hits, while indexed names stay bounded.
const RESOLVED_CAP: usize = 100_000;

/// Options of an [`S7PlusDriver`]: start from [`S7PlusOptions::default`] and change what differs, with the
/// `with_*` builders or by setting the fields. JSON: an object of these fields, durations in seconds, missing ones default.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct S7PlusOptions {
    /// Timeout of the TCP connect and of each socket read and write; None blocks forever. Default 10 s (a large
    /// browse reply arrives over several seconds, but never 10 s without a byte).
    #[serde(with = "crate::json::opt_secs")]
    pub socket_timeout: Option<Duration>,
    /// Browse the symbol table on `open` (and on a reconnect that needs it). With false, the first request that
    /// needs a tag name browses. Default true.
    pub init_tags: bool,
    /// SHA-256 fingerprint of the PLC certificate to require, hex with or without `:`. None accepts any
    /// certificate (the default; see [`S7PlusDriver::certificate_fingerprint`]).
    pub tls_fingerprint: Option<String>,
}

impl Default for S7PlusOptions {
    fn default() -> Self {
        S7PlusOptions {
            socket_timeout: Some(Duration::from_secs(10)),
            init_tags: true,
            tls_fingerprint: None,
        }
    }
}

impl S7PlusOptions {
    /// With this socket timeout (None blocks forever).
    pub fn with_socket_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.socket_timeout = timeout;
        self
    }

    /// Browsing on `open` on or off.
    pub fn with_init_tags(mut self, init_tags: bool) -> Self {
        self.init_tags = init_tags;
        self
    }

    /// With this certificate pin (None accepts any certificate).
    pub fn with_tls_fingerprint(mut self, fingerprint: Option<String>) -> Self {
        self.tls_fingerprint = fingerprint;
        self
    }

    /// The session options an S7 driver uses by default: [`SessionOptions::default`] with a 15 s keep-alive
    /// (the PLC's idle timeout is unknown; spec 10.7 suggests 10 to 20 s).
    pub fn default_session() -> SessionOptions {
        SessionOptions {
            keep_alive: Some(Duration::from_secs(15)),
            ..SessionOptions::default()
        }
    }
}

/// Every error on the link is a CommError (the session reconnects on those).
fn fatal(e: Error) -> Error {
    match e {
        Error::Comm { .. } => e,
        other => Error::comm(CommKind::Protocol, other.to_string()),
    }
}

fn not_connected() -> Error {
    Error::comm(CommKind::NotConnected, "not connected: call open() first")
}

/// A TagError for an item error (spec 12): classified by its low 16 bits.
fn item_error(code: u64) -> TagError {
    let low = error_code(code);
    let kind = match low {
        -255 | -61 => ErrorKind::NotFound,
        -17 => ErrorKind::TableChanged,
        _ => ErrorKind::Device,
    };
    let message = match low {
        -255 => "no such LID: the program changed".to_string(),
        -61 => "array index out of range".to_string(),
        -17 => "symbol CRC mismatch: the program changed".to_string(),
        _ => String::new(),
    };
    let text = format!("S7 item error 0x{code:016X} ({low})");
    let message = if message.is_empty() {
        text
    } else {
        format!("{text}: {message}")
    };
    TagError::new(message, kind)
}

/// True for the item errors that mean the symbol table is out of date.
fn program_changed(code: u64) -> bool {
    matches!(error_code(code), -17 | -255)
}

fn wstring(v: &WireValue) -> Option<String> {
    match v.as_scalar()? {
        Scalar::WString(s) => Some(s.clone()),
        _ => None,
    }
}

fn ascii(bytes: &[u8]) -> Option<String> {
    let s: String = bytes
        .iter()
        .map(|&b| char::from(b))
        .collect::<String>()
        .trim_matches(|c: char| c == '\0' || c.is_whitespace())
        .to_string();
    (!s.is_empty()).then_some(s)
}

/// Fills order number, serial, hardware and firmware version from the identification blob (spec 13.7).
fn identification(info: &mut CpuInfo, v: &WireValue) {
    let Some(Scalar::Blob(blob)) = v.as_scalar() else {
        return;
    };
    let b = &blob.data;
    info.order_number = b.get(8..27).and_then(ascii);
    info.serial_number = b.get(28..44).and_then(ascii);
    info.hardware_version = b.get(45).copied();
    if let Some(fw) = b.get(47..50) {
        info.firmware = Some(format!("V{}.{}.{}", fw[0], fw[1], fw[2]));
    }
}

/// `"V3.1"` from ServerSessionVersion element 319 (`1;<order number>;V3.1`).
fn session_firmware(version: &[u8]) -> Option<String> {
    let v = WireValue::decode(&mut Cursor::new(version)).ok()?;
    let Some(Scalar::Struct(s)) = v.as_scalar() else {
        return None;
    };
    let Struct::Normal { elements, .. } = s.as_ref() else {
        return None;
    };
    let text = elements
        .iter()
        .find(|(id, _)| *id == 319)
        .and_then(|(_, v)| wstring(v))?;
    text.rsplit(';').next().map(str::to_string)
}

/// Low 16 bits of the item error a CPU gives for a whole array of structures it will not send in one piece,
/// while its elements read (spec 11.6).
const TOO_LARGE: i16 = -47;
/// A whole array of structures refused as too large is read element by element up to this many elements; a
/// larger one keeps the item error (a PLC's declared count is not trusted to size a request list).
const MAX_ELEMENT_READS: u64 = 100_000;
/// The item error of a symbol CRC mismatch (spec 11.7, 12); also given to a whole structure whose packed value
/// has another type than the symbols say.
const CRC_MISMATCH: u64 = 0x8009_8900_12C9_FFEF;

/// What identifies an address for [`S7Plus::unchecked`]: area, sub-area and LIDs.
type CheckKey = (u32, u32, Vec<u32>);

fn check_key(item: &ItemAddress) -> CheckKey {
    (item.area, item.sub_area, item.lids.clone())
}

/// True if `v`, read for a whole structure (or an array of them, or one element of one) that `a` names with CRC
/// 0, is not a packed value of the type and interface version the symbols say: the program changed. A whole
/// structure takes no CRC (spec 11.7), so this is its only check. A packed value carries its type and the type's
/// interface timestamp (spec 13.4, attribute 529); after a download, the old address may also hold a scalar of
/// another member, which is no packed value at all (seen on a CPU 1516).
fn other_type(tree: &SymbolTree, a: &Address, v: &WireValue) -> bool {
    if a.item.crc != 0 || a.leaf.softdatatype != sdt::STRUCT {
        return false;
    }
    let Some(t) = a.leaf.layout.relation.and_then(|rid| tree.types.get(&rid)) else {
        return false;
    };
    let ours = |s: &Scalar| match s {
        Scalar::Struct(s) => match s.as_ref() {
            Struct::Packed { id, timestamp, .. } => {
                same_type(*id, t.rid) && *timestamp == t.timestamp
            }
            Struct::Normal { .. } => false,
        },
        _ => false,
    };
    match &v.payload {
        Payload::Scalar(s) => !ours(s),
        Payload::Array(items) => items.is_empty() || !items.iter().all(ours),
        _ => true,
    }
}

/// A packed value's type id names type `rid`: equal, or the same PLC data type in another form (spec 13.5).
fn same_type(id: u32, rid: u32) -> bool {
    id == rid
        || (ids::UDT_RID_FORMS.contains(&(id & 0xFFFF_0000))
            && ids::UDT_RID_FORMS.contains(&(rid & 0xFFFF_0000))
            && id & 0xFFFF == rid & 0xFFFF)
}

/// One write ready to send.
struct PendingWrite {
    /// Its position in the call.
    pos: usize,
    /// The CPU checks its CRC (it is not in [`S7Plus::unchecked`]).
    checked: bool,
    item: ItemAddress,
    wire: WireValue,
    /// Its encoded size in a request.
    bytes: usize,
}
/// FB instances inside FB instances are read member by member this deep at most.
const MAX_FB_DEPTH: usize = 8;

/// Why an item, or a part of a name read in pieces, failed: its item error and where below the name
/// (`.Member`, `[3]`, empty for the name itself).
#[derive(Clone, Debug)]
struct Failure {
    code: u64,
    at: String,
    /// The error itself when it is not an item error: a request the PLC refused whole, or a value no type can
    /// hold.
    error: Option<TagError>,
}

impl Failure {
    fn new(code: u64) -> Self {
        Failure {
            code,
            at: String::new(),
            error: None,
        }
    }

    /// An item of a request the PLC refused whole (a negative return value without item errors).
    fn refused(e: &Error) -> Self {
        Failure {
            code: 0,
            at: String::new(),
            error: Some(TagError::new(e.to_string(), ErrorKind::Device)),
        }
    }

    /// A value the PLC sent that its type cannot hold (a DTL of month 13).
    fn invalid(e: TagError) -> Self {
        Failure {
            code: 0,
            at: String::new(),
            error: Some(e),
        }
    }

    /// The same failure seen one step up, from the part `step` names.
    fn at(self, step: &str) -> Self {
        Failure {
            at: format!("{step}{}", self.at),
            ..self
        }
    }

    fn error(&self, tag: &str) -> TagError {
        let mut e = self.error.clone().unwrap_or_else(|| item_error(self.code));
        if !self.at.is_empty() {
            e.message = format!("{tag}{}: {}", self.at, e.message);
        }
        e
    }
}

/// One item's value and data type, or why it failed.
type ItemRead = std::result::Result<(Value, String), Failure>;

/// What a name reads: one item, or the members of an FB instance read one by one and assembled into a structure
/// by member name (a whole FB instance comes back as a structure of numbered elements, spec 13.5 offset-info
/// type 15 and the bench notes).
enum Plan {
    Item(Address),
    Members {
        data_type: String,
        members: Vec<(String, Plan)>,
    },
}

impl Plan {
    fn new(tree: &SymbolTree, a: Address, depth: usize) -> Plan {
        if a.leaf.layout.is_fb_instance()
            && !a.element
            && depth < MAX_FB_DEPTH
            && let Some(members) = tree.members_of(&a)
        {
            return Plan::Members {
                data_type: tree.data_type(&a),
                members: members
                    .into_iter()
                    .map(|(name, m)| (name, Plan::new(tree, m, depth + 1)))
                    .collect(),
            };
        }
        Plan::Item(a)
    }

    /// The items to read, in the order `assemble` takes their results.
    fn addresses(&self, out: &mut Vec<Address>) {
        match self {
            Plan::Item(a) => out.push(a.clone()),
            Plan::Members { members, .. } => {
                for (_, plan) in members {
                    plan.addresses(out);
                }
            }
        }
    }

    fn data_type(&self, tree: &SymbolTree) -> String {
        match self {
            Plan::Item(a) => tree.data_type(a),
            Plan::Members { data_type, .. } => data_type.clone(),
        }
    }

    /// The value from the results of `addresses`, in order. A failed member fails the whole name.
    fn assemble(&self, reads: &mut impl Iterator<Item = ItemRead>) -> ItemRead {
        match self {
            // read_addresses returns one result per address, so this always has one
            Plan::Item(_) => reads.next().unwrap_or_else(|| Err(Failure::new(0))),
            Plan::Members { data_type, members } => {
                let mut values = IndexMap::new();
                let mut failure = None;
                for (name, plan) in members {
                    match plan.assemble(reads) {
                        Ok((value, _)) => {
                            values.insert(name.clone(), value);
                        }
                        Err(f) => {
                            failure.get_or_insert(f.at(&format!(".{name}")));
                        }
                    }
                }
                match failure {
                    Some(f) => Err(f),
                    None => Ok((Value::Struct(values), data_type.clone())),
                }
            }
        }
    }
}

/// The S7comm-plus driver's state: the link, the symbol tree and what `open` read.
pub(crate) struct S7Plus {
    host: String,
    port: u16,
    options: S7PlusOptions,
    pin: Option<Fingerprint>,
    link: Option<Link>,
    /// `link.is_some()`, readable without the state lock.
    up: Arc<AtomicBool>,
    /// Struct 306 of the current session.
    session_version: Option<Vec<u8>>,
    /// Struct 306 of the session the tree was browsed in.
    browsed_version: Option<Vec<u8>>,
    /// The tree was browsed on the current link. An element's CRC is its array's, which leaves out the upper
    /// bounds of a multi-dimensional array (spec 11.7), so the PLC may not catch an index computed from an old
    /// tree: indexed names browse first after a reconnect that kept the tree.
    checked: bool,
    tree: Option<Arc<SymbolTree>>,
    /// +1 each browse whose result differs.
    tree_generation: u64,
    /// A write saw a CRC / LID error: browse before the next request.
    stale: bool,
    /// The current read or write browsed: a CRC refused now is a rule this CPU does not follow, not a change.
    fresh: bool,
    /// Addresses whose program-change check (CRC, or a whole structure's type) the PLC refused right after a
    /// browse: sent with CRC 0 and not checked, for the life of the driver.
    unchecked: HashSet<CheckKey>,
    last_error_browse: Option<Instant>,
    /// Names resolved with the current tree (misses are not kept), at most `resolved_cap`.
    resolved: HashMap<String, Address>,
    /// `RESOLVED_CAP` (smaller in tests).
    resolved_cap: usize,
    max_read: usize,
    max_write: usize,
    info: CpuInfo,
    fingerprint: SeenFingerprint,
    /// The session's wire counters, given to each new link.
    traffic: Arc<Traffic>,
}

impl S7Plus {
    fn new(host: String, port: u16, options: S7PlusOptions, pin: Option<Fingerprint>) -> Self {
        S7Plus {
            host,
            port,
            options,
            pin,
            link: None,
            up: Arc::new(AtomicBool::new(false)),
            session_version: None,
            browsed_version: None,
            checked: false,
            tree: None,
            tree_generation: 0,
            stale: false,
            fresh: false,
            unchecked: HashSet::new(),
            last_error_browse: None,
            resolved: HashMap::new(),
            resolved_cap: RESOLVED_CAP,
            max_read: DEFAULT_LIMIT,
            max_write: DEFAULT_LIMIT,
            info: CpuInfo::default(),
            fingerprint: Arc::new(Mutex::new(None)),
            traffic: Arc::default(),
        }
    }

    fn set_link(&mut self, link: Option<Link>) {
        self.up.store(link.is_some(), Ordering::SeqCst);
        self.link = link;
    }

    /// Runs `f` on the link; any error drops the link (every link error is fatal, spec 12), except a
    /// RequestError, which is raised before anything is sent (a request too large for one frame).
    fn io<R>(&mut self, f: impl FnOnce(&mut Link) -> Result<R>) -> Result<R> {
        let link = self.link.as_mut().ok_or_else(not_connected)?;
        match f(link) {
            Ok(v) => Ok(v),
            Err(e @ Error::Request { .. }) => Err(e),
            Err(e) => {
                self.set_link(None);
                Err(fatal(e))
            }
        }
    }

    /// As [`io`](Self::io) for a Get/SetMultiVariables: a request the PLC refused whole (a negative return
    /// value without item errors, spec 12) keeps the link and comes back as the inner error, for its items to
    /// fail one by one.
    fn request<R>(
        &mut self,
        f: impl FnOnce(&mut Link) -> Result<R>,
    ) -> Result<std::result::Result<R, Error>> {
        let link = self.link.as_mut().ok_or_else(not_connected)?;
        match f(link) {
            Ok(v) => Ok(Ok(v)),
            Err(e @ Error::Response { .. }) => Ok(Err(e)),
            Err(e @ Error::Request { .. }) => Err(e),
            Err(e) => {
                self.set_link(None);
                Err(fatal(e))
            }
        }
    }

    /// As [`io`](Self::io) for optional information: a refused request (negative return value) keeps the link.
    fn io_optional<R>(&mut self, f: impl FnOnce(&mut Link) -> Result<R>) -> Option<R> {
        let link = self.link.as_mut()?;
        match f(link) {
            Ok(v) => Some(v),
            Err(e) => {
                log::info!("S7comm-plus optional request failed: {e}");
                if matches!(e, Error::Comm { .. }) {
                    self.set_link(None);
                }
                None
            }
        }
    }

    /// Connect steps 1 to 8 (and the browse): Ok(false) if the COTP connection was refused.
    fn connect(&mut self, browse: impl FnOnce(&Self) -> bool) -> Result<bool> {
        let Some(link) = Link::connect(
            &self.host,
            self.port,
            self.options.socket_timeout,
            self.pin,
            &self.fingerprint,
            &self.traffic,
        )
        .map_err(fatal)?
        else {
            return Ok(false);
        };
        self.session_version = Some(link.session_version.clone());
        self.checked = false;
        self.set_link(Some(link));
        let result = self.after_connect(browse);
        if result.is_err() {
            self.set_link(None);
        }
        result.map(|()| true)
    }

    fn after_connect(&mut self, browse: impl FnOnce(&Self) -> bool) -> Result<()> {
        self.read_limits();
        self.read_identity();
        if self.link.is_none() {
            return Err(not_connected());
        }
        if browse(self) {
            self.browse()?;
        }
        Ok(())
    }

    /// System limits (spec 10.5, optional), the five items as captured; 100 where an item fails or reads 0, and
    /// for both when the PLC refuses the request.
    fn read_limits(&mut self) {
        let items: Vec<ItemAddress> = [1000, 1001, 0, 1, 2]
            .into_iter()
            .map(|lid| ItemAddress {
                crc: 0,
                area: ids::OBJECT_ROOT,
                sub_area: ids::SYSTEM_LIMITS,
                lids: vec![lid],
            })
            .collect();
        let reply = self.io_optional(|l| l.get_multi(&items));
        let limit = |n: u32| {
            reply
                .iter()
                .flat_map(|r| &r.values)
                .find(|(i, _)| *i == n)
                .and_then(|(_, v)| v.as_scalar()?.as_i128())
                .and_then(|v| usize::try_from(v).ok())
                .filter(|&v| v > 0)
                .unwrap_or(DEFAULT_LIMIT)
        };
        self.max_read = limit(1);
        self.max_write = limit(2);
    }

    /// PLC name and identification (spec 13.7); a failure is logged and leaves them None.
    fn read_identity(&mut self) {
        let name = self.io_optional(|l| l.get_var(ids::CPU_COMMON, ids::ATTR_NAME));
        self.info.name = name.as_ref().and_then(wstring);
        let ident = self.io_optional(|l| l.get_var(ids::CPU_PROXY, ids::ATTR_IDENTIFICATION));
        if let Some(v) = ident {
            identification(&mut self.info, &v);
        }
        if self.info.firmware.is_none() {
            self.info.firmware = self.session_version.as_deref().and_then(session_firmware);
        }
    }

    /// Reads the symbol table (spec 13.2 to 13.4). Returns true if it differs from the one before.
    fn browse(&mut self) -> Result<bool> {
        let started = Instant::now();
        let blocks = self.io(|l| l.explore(&Explore::block_list()))?;
        let dbs = browse::data_blocks(&blocks.objects);
        let mut db_types = HashMap::new();
        let items: Vec<ItemAddress> = dbs
            .iter()
            .map(|(_, n)| ItemAddress {
                crc: 0,
                area: ids::DB_AREA_BASE + n,
                sub_area: ids::DB_VALUE_ACTUAL,
                lids: vec![1],
            })
            .collect();
        for chunk in items.chunks(self.max_read.max(1)) {
            let reply = self.io(|l| l.get_multi(chunk))?;
            for (n, v) in reply.values {
                let item = &chunk[self.reply_index(chunk.len(), n)?];
                if let Some(Scalar::Rid(rid)) = v.as_scalar() {
                    db_types.insert(item.area - ids::DB_AREA_BASE, *rid);
                }
            }
        }
        let info = self.io(|l| l.explore(&Explore::children(ids::TYPE_INFO_CONTAINER, &[])))?;
        let types = browse::type_infos(&info.objects);
        let mut tree = SymbolTree::new(dbs, &db_types, types);
        tree.name_blocks(&blocks.objects);
        log::info!(
            "S7comm-plus browse: {} data blocks, {} types in {:.1} s",
            tree.dbs.len(),
            tree.types.len(),
            started.elapsed().as_secs_f64()
        );
        let changed = self
            .tree
            .as_ref()
            .is_none_or(|old| old.signature() != tree.signature());
        if changed {
            self.tree_generation += 1;
        }
        self.tree = Some(Arc::new(tree));
        self.browsed_version.clone_from(&self.session_version);
        self.checked = true;
        self.stale = false;
        self.fresh = true;
        self.resolved.clear();
        Ok(changed)
    }

    fn tree(&mut self) -> Result<Arc<SymbolTree>> {
        self.tree_for(&[])
    }

    /// The tree for resolving `names`: browsed first if there is none, it is stale, or a name has an index and
    /// the tree was not browsed on this link.
    fn tree_for(&mut self, names: &[&str]) -> Result<Arc<SymbolTree>> {
        let indexed = || names.iter().any(|n| n.contains('['));
        if self.tree.is_none() || self.stale || (!self.checked && indexed()) {
            self.browse()?;
        }
        self.tree.clone().ok_or_else(not_connected)
    }

    fn resolve(&mut self, tree: &SymbolTree, name: &str) -> std::result::Result<Address, TagError> {
        if let Some(cached) = self.resolved.get(name) {
            return Ok(cached.clone());
        }
        let resolved = tree.resolve(name)?;
        if self.resolved.len() >= self.resolved_cap {
            self.resolved.clear();
        }
        self.resolved.insert(name.to_string(), resolved.clone());
        Ok(resolved)
    }

    /// Position of item number `n` (1-based) in a request of `len` items. The link checks that each item number
    /// appears once; a reply that still names another item is fatal here too.
    fn reply_index(&mut self, len: usize, n: u32) -> Result<usize> {
        match (n as usize).checked_sub(1).filter(|&i| i < len) {
            Some(i) => Ok(i),
            None => {
                self.set_link(None);
                Err(Error::comm(
                    CommKind::Protocol,
                    format!("S7comm-plus reply names item {n} of a request of {len} items"),
                ))
            }
        }
    }

    /// The item address `a` is sent with: its CRC, or 0 once the CPU refused the check for it
    /// ([`unchecked`](Self::unchecked)).
    fn wire_item(&self, a: &Address) -> ItemAddress {
        let mut item = a.item.clone();
        if self.unchecked.contains(&check_key(&item)) {
            item.crc = 0;
        }
        item
    }

    /// True if a program change at `a` is detected: by the CPU (its CRC), or here (a whole structure's type).
    fn is_checked(&self, a: &Address) -> bool {
        !self.unchecked.contains(&check_key(&a.item))
    }

    /// Reads `addresses` in requests of at most `max_read`, one result per address in order. A whole array of
    /// structures the PLC refuses as too large (item error -47, spec 11.6) is read element by element and
    /// assembled. A request the PLC refuses whole fails each of its items and keeps the link.
    fn read_addresses(
        &mut self,
        tree: &SymbolTree,
        addresses: &[Address],
    ) -> Result<Vec<ItemRead>> {
        let mut reads: Vec<Option<ItemRead>> = vec![None; addresses.len()];
        let limit = self.max_read.max(1);
        let mut start = 0;
        while start < addresses.len() {
            // a whole array of structures in a standard DB is read as a byte range; the DB's interface timestamp,
            // read once per DB in the same request, says that its layout is still the browsed one
            let mut items: Vec<ItemAddress> = Vec::new();
            let mut owners: Vec<Option<usize>> = Vec::new();
            let mut stamps: Vec<(u32, u32)> = Vec::new(); // (area, item number)
            let mut end = start;
            while end < addresses.len() {
                let a = &addresses[end];
                let block = tree.standard_block(a);
                let stamp = block.is_some() && !stamps.iter().any(|(area, _)| *area == a.item.area);
                if end > start && items.len() + 1 + usize::from(stamp) > limit {
                    break;
                }
                if stamp {
                    items.push(ItemAddress {
                        crc: 0,
                        lids: vec![ids::DB_TIMESTAMP_LID],
                        ..a.item.clone()
                    });
                    owners.push(None);
                    stamps.push((a.item.area, items.len() as u32));
                }
                items.push(block.map_or_else(|| self.wire_item(a), |(item, _)| item));
                owners.push(Some(end));
                end += 1;
            }
            let reply = match self.request(|l| l.get_multi(&items))? {
                Ok(reply) => reply,
                Err(refused) => {
                    for read in &mut reads[start..end] {
                        *read = Some(Err(Failure::refused(&refused)));
                    }
                    start = end;
                    continue;
                }
            };
            let stamp_of = |area: u32| {
                let (_, n) = stamps.iter().find(|(a, _)| *a == area)?;
                match reply.values.iter().find(|(i, _)| i == n)?.1.as_scalar()? {
                    Scalar::ULInt(t) => Some(*t),
                    _ => None,
                }
            };
            for (n, v) in &reply.values {
                let Some(i) = owners[self.reply_index(items.len(), *n)?] else {
                    continue;
                };
                let a = &addresses[i];
                let block = tree.standard_block(a);
                let (changed, v) = match &block {
                    Some((_, db_type)) => (
                        stamp_of(a.item.area) != tree.types.get(db_type).map(|t| t.timestamp),
                        values::standard_array(a, v),
                    ),
                    None => (other_type(tree, a, v), v.clone()),
                };
                reads[i] = Some(if changed && self.is_checked(a) {
                    Err(Failure::new(CRC_MISMATCH))
                } else if changed && block.is_some() {
                    // bytes are never read without the check: element by element instead (below), where each
                    // value names its type
                    Err(Failure::new(u64::from(TOO_LARGE as u16)))
                } else {
                    values::read_value(tree, a, &v).map_err(Failure::invalid)
                });
            }
            for (n, code) in reply.errors {
                if let Some(i) = owners[self.reply_index(items.len(), n)?] {
                    reads[i] = Some(Err(Failure::new(code)));
                }
            }
            start = end;
        }
        // A check refused right after this request browsed is a rule this CPU does not follow (spec 11.7 has
        // types it was never tried on), not a program change: those addresses go unchecked from now on.
        if self.fresh {
            let refused: Vec<usize> = (0..addresses.len())
                .filter(|&i| {
                    self.is_checked(&addresses[i])
                        && matches!(&reads[i], Some(Err(f)) if error_code(f.code) == -17)
                })
                .collect();
            if !refused.is_empty() {
                for &i in &refused {
                    log::warn!(
                        "S7comm-plus: the PLC refuses the program-change check of {} although the symbols are \
                         fresh; it is read without the check from now on",
                        addresses[i].item.access()
                    );
                    self.unchecked.insert(check_key(&addresses[i].item));
                }
                let again: Vec<Address> = refused.iter().map(|&i| addresses[i].clone()).collect();
                let mut results = self.read_addresses(tree, &again)?.into_iter();
                for i in refused {
                    reads[i] = results.next();
                }
            }
        }
        let refused: Vec<usize> = (0..addresses.len())
            .filter(|&i| {
                let a = &addresses[i];
                matches!(&reads[i], Some(Err(f)) if error_code(f.code) == TOO_LARGE)
                    && a.leaf.layout.is_struct_array()
                    && !a.element
                    && a.leaf.layout.total() <= MAX_ELEMENT_READS
            })
            .collect();
        if !refused.is_empty() {
            let elements: Vec<Address> = refused
                .iter()
                .flat_map(|&i| {
                    let a = &addresses[i];
                    (0..a.leaf.layout.total()).map(move |e| tree.element_of(a, e as u32))
                })
                .collect();
            log::debug!(
                "S7comm-plus: {} arrays of structures refused whole, reading their {} elements",
                refused.len(),
                elements.len()
            );
            let mut element_reads = self.read_addresses(tree, &elements)?.into_iter();
            for i in refused {
                let a = &addresses[i];
                let mut values = Vec::new();
                let mut failure = None;
                for e in 0..a.leaf.layout.total() {
                    match element_reads.next() {
                        Some(Ok((value, _))) => values.push(value),
                        Some(Err(f)) => {
                            failure.get_or_insert(f.at(&format!(
                                "[{}]",
                                browse::index_label(&a.leaf.layout, e as u32)
                            )));
                        }
                        None => break,
                    }
                }
                reads[i] = Some(match failure {
                    Some(f) => Err(f),
                    None => Ok((Value::Array(values), tree.data_type(a))),
                });
            }
        }
        reads
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| {
                Error::comm(
                    CommKind::Protocol,
                    "S7comm-plus read reply left out an item",
                )
            })
    }

    /// Reads the names at `positions` into `out`. Returns the positions whose item error means the program
    /// changed.
    fn read_positions(
        &mut self,
        tree: &SymbolTree,
        tags: &[&str],
        positions: &[usize],
        out: &mut [Option<TagResult>],
    ) -> Result<Vec<usize>> {
        let mut plans = Vec::with_capacity(positions.len());
        for &pos in positions {
            match self.resolve(tree, tags[pos]) {
                Ok(a) => plans.push((pos, Plan::new(tree, a, 0))),
                Err(e) => out[pos] = Some(failed(tags[pos], e)),
            }
        }
        let mut addresses = Vec::new();
        for (_, plan) in &plans {
            plan.addresses(&mut addresses);
        }
        let mut reads = self.read_addresses(tree, &addresses)?.into_iter();
        let mut changed = Vec::new();
        for (pos, plan) in plans {
            let tag = tags[pos].to_string();
            out[pos] = Some(match plan.assemble(&mut reads) {
                Ok((value, data_type)) => TagResult {
                    tag,
                    value: Some(value),
                    data_type: Some(data_type),
                    error: None,
                },
                Err(f) => {
                    if program_changed(f.code) {
                        changed.push(pos);
                    }
                    TagResult {
                        tag,
                        value: None,
                        data_type: Some(plan.data_type(tree)),
                        error: Some(f.error(tags[pos])),
                    }
                }
            });
        }
        Ok(changed)
    }

    /// True if an item error that means the program changed may browse now (at most once per
    /// `ERROR_BROWSE_INTERVAL`); records the browse.
    fn error_browse_due(&mut self) -> bool {
        let due = self
            .last_error_browse
            .is_none_or(|t| t.elapsed() >= ERROR_BROWSE_INTERVAL);
        if due {
            self.last_error_browse = Some(Instant::now());
        }
        due
    }

    fn read_tags(&mut self, tags: &[&str]) -> Result<Vec<TagResult>> {
        if self.link.is_none() {
            return Err(not_connected());
        }
        self.fresh = false;
        let tree = self.tree_for(tags)?;
        let mut out: Vec<Option<TagResult>> = vec![None; tags.len()];
        let all: Vec<usize> = (0..tags.len()).collect();
        let changed = self.read_positions(&tree, tags, &all, &mut out)?;
        if !changed.is_empty() && self.error_browse_due() {
            log::info!(
                "S7comm-plus: {} items report a program change, browsing again",
                changed.len()
            );
            self.browse()?;
            let tree = self.tree()?;
            self.read_positions(&tree, tags, &changed, &mut out)?;
        }
        Ok(out
            .into_iter()
            .zip(tags)
            .map(|(r, tag)| {
                r.unwrap_or_else(|| failed(tag, TagError::comm(CommKind::Protocol, "no result")))
            })
            .collect())
    }

    /// Reads the whole structures `writes` names (position, address), as [`values::encode_struct`] needs them. One
    /// that fails has its error in `out`; if the program changed, its position is in the second list.
    fn read_structs(
        &mut self,
        tree: &SymbolTree,
        writes: &[(usize, Address)],
        out: &mut [TagResult],
    ) -> Result<(HashMap<usize, WireValue>, Vec<usize>)> {
        let mut now = HashMap::new();
        let mut changed = Vec::new();
        for chunk in writes.chunks(self.max_read.max(1)) {
            let items: Vec<ItemAddress> = chunk.iter().map(|(_, a)| a.item.clone()).collect();
            let reply = match self.request(|l| l.get_multi(&items))? {
                Ok(reply) => reply,
                Err(refused) => {
                    for (pos, _) in chunk {
                        out[*pos].error = Some(Failure::refused(&refused).error(&out[*pos].tag));
                    }
                    continue;
                }
            };
            let mut errors = reply.errors;
            for (n, v) in reply.values {
                let (pos, a) = &chunk[self.reply_index(chunk.len(), n)?];
                if other_type(tree, a, &v) {
                    errors.push((n, CRC_MISMATCH));
                } else {
                    now.insert(*pos, v);
                }
            }
            for (n, code) in errors {
                let (pos, _) = &chunk[self.reply_index(chunk.len(), n)?];
                out[*pos].error = Some(item_error(code));
                if program_changed(code) {
                    changed.push(*pos);
                }
            }
        }
        Ok((now, changed))
    }

    /// Resolves and encodes the writes at `positions` into `out` (type, or the tag's error); returns those to
    /// send, and the positions of whole structures whose type changed in the PLC. A whole structure is read first.
    fn prepare_writes(
        &mut self,
        tree: &SymbolTree,
        items: &[(&str, Value)],
        positions: &[usize],
        out: &mut [TagResult],
    ) -> Result<(Vec<PendingWrite>, Vec<usize>)> {
        let mut ready = Vec::new();
        let mut structs = Vec::new();
        for &pos in positions {
            if let Ok(a) = self.resolve(tree, items[pos].0)
                && values::struct_to_write(&a).is_some()
            {
                structs.push((pos, a));
            }
        }
        let (mut now, changed) = self.read_structs(tree, &structs, out)?;
        for &pos in positions {
            let (tag, value) = &items[pos];
            let read = now.remove(&pos);
            if read.is_none() && structs.iter().any(|(p, _)| *p == pos) {
                continue; // its read failed
            }
            out[pos].error = None;
            let a = match self.resolve(tree, tag) {
                Ok(a) => a,
                Err(e) => {
                    out[pos].error = Some(e);
                    continue;
                }
            };
            out[pos].data_type = Some(tree.data_type(&a));
            let rid = values::struct_to_write(&a);
            let wire = match rid.zip(read) {
                Some((rid, read)) => values::encode_struct(tree, tag, rid, value, read),
                None => values::encode(tree, tag, &a, value),
            };
            let wire = match wire {
                Ok(wire) => wire,
                Err(e) => {
                    out[pos].error = Some(e);
                    continue;
                }
            };
            let item = self.wire_item(&a);
            let mut size = Vec::new();
            item.encode(&mut size);
            wire.encode(&mut size);
            if size.len() + 5 > MAX_WRITE_BYTES {
                out[pos].error = Some(TagError::new(
                    format!("{tag}: value too large for one request"),
                    ErrorKind::BadRequest,
                ));
                continue;
            }
            ready.push(PendingWrite {
                pos,
                // a structure carries its type and timestamp, which cannot be left out
                checked: rid.is_none() && self.is_checked(&a),
                item,
                wire,
                bytes: size.len() + 5,
            });
        }
        Ok((ready, changed))
    }

    /// Sends `ready` in requests of at most `max_write` items and `MAX_WRITE_BYTES`, setting each refused item's
    /// error in `out`. Returns the positions whose item error means the program changed.
    fn send_writes(&mut self, ready: &[PendingWrite], out: &mut [TagResult]) -> Result<Vec<usize>> {
        let mut changed = Vec::new();
        let mut start = 0;
        while start < ready.len() {
            let mut end = start;
            let mut bytes = 0;
            // every item fits alone (checked in prepare_writes), so each chunk takes at least one
            while end < ready.len()
                && end - start < self.max_write.max(1)
                && bytes + ready[end].bytes <= MAX_WRITE_BYTES
            {
                bytes += ready[end].bytes;
                end += 1;
            }
            let chunk = &ready[start..end];
            let request: Vec<(ItemAddress, WireValue)> = chunk
                .iter()
                .map(|w| (w.item.clone(), w.wire.clone()))
                .collect();
            match self.request(|l| l.set_multi(&request))? {
                Ok(reply) => {
                    for (n, code) in reply.errors {
                        let w = &chunk[self.reply_index(chunk.len(), n)?];
                        if program_changed(code) {
                            changed.push(w.pos);
                        }
                        out[w.pos].error = Some(item_error(code));
                    }
                }
                Err(refused) => {
                    for w in chunk {
                        out[w.pos].error = Some(Failure::refused(&refused).error(&out[w.pos].tag));
                    }
                }
            }
            start = end;
        }
        Ok(changed)
    }

    /// Writes `items`. An item refused because the program changed is written again after a browse (at most once
    /// per `ERROR_BROWSE_INTERVAL`): a refused item was not written, and its name may now point elsewhere.
    fn write_tags(&mut self, items: &[(&str, Value)]) -> Result<Vec<TagResult>> {
        if self.link.is_none() {
            return Err(not_connected());
        }
        self.fresh = false;
        let names: Vec<&str> = items.iter().map(|(tag, _)| *tag).collect();
        let tree = self.tree_for(&names)?;
        let mut out: Vec<TagResult> = items
            .iter()
            .map(|(tag, value)| TagResult {
                tag: (*tag).to_string(),
                value: Some(value.clone()),
                data_type: None,
                error: None,
            })
            .collect();
        let all: Vec<usize> = (0..items.len()).collect();
        let (ready, mut changed) = self.prepare_writes(&tree, items, &all, &mut out)?;
        changed.extend(self.send_writes(&ready, &mut out)?);
        if changed.is_empty() {
            return Ok(out);
        }
        if !self.error_browse_due() {
            self.stale = true;
            return Ok(out);
        }
        log::info!(
            "S7comm-plus: {} writes report a program change, browsing again",
            changed.len()
        );
        self.browse()?;
        let tree = self.tree()?;
        let (ready, _) = self.prepare_writes(&tree, items, &changed, &mut out)?;
        let refused = self.send_writes(&ready, &mut out)?;
        // refused again right after the browse: a check this CPU does not follow (see read_addresses)
        let unchecked: Vec<usize> = ready
            .iter()
            .filter(|w| w.checked && refused.contains(&w.pos))
            .map(|w| {
                log::warn!(
                    "S7comm-plus: the PLC refuses the program-change check of {} although the symbols are \
                     fresh; it is written without the check from now on",
                    w.item.access()
                );
                self.unchecked.insert(check_key(&w.item));
                w.pos
            })
            .collect();
        if !unchecked.is_empty() {
            let (ready, _) = self.prepare_writes(&tree, items, &unchecked, &mut out)?;
            self.send_writes(&ready, &mut out)?;
        }
        Ok(out)
    }

    fn plc_info(&mut self) -> Result<CpuInfo> {
        if self.link.is_none() {
            return Err(not_connected());
        }
        if self.info.name.is_none() || self.info.order_number.is_none() {
            self.read_identity();
        }
        let mut info = self.info.clone();
        if let Some(v) =
            self.io_optional(|l| l.get_var(ids::AS_ROOT, ids::ATTR_ENGINEERING_VERSION))
            && let Some(items) = v.as_array()
        {
            let parts: Vec<String> = items
                .iter()
                .take(4)
                .filter_map(|s| s.as_i128().map(|n| n.to_string()))
                .collect();
            info.engineering_version = (!parts.is_empty()).then(|| parts.join("."));
        }
        if let Some(v) =
            self.io_optional(|l| l.get_var(ids::RELEASE_MANAGEMENT_ROOT, ids::ATTR_PROJECT))
            && let Payload::Array(items) = &v.payload
            && let Some(Scalar::WString(project)) = items.get(2)
        {
            info.project = Some(project.clone());
        }
        let session = self.link.as_ref().map_or(0, |l| l.session);
        if let Some(v) = self.io_optional(|l| l.get_var(session, ids::ATTR_PROTECTION_LEVEL)) {
            info.protection_level = v
                .as_scalar()
                .and_then(Scalar::as_i128)
                .and_then(|n| u32::try_from(n).ok());
        }
        if self.link.is_none() {
            return Err(not_connected());
        }
        info.max_read = self.max_read;
        info.max_write = self.max_write;
        Ok(info)
    }
}

fn failed(tag: &str, error: TagError) -> TagResult {
    TagResult {
        tag: tag.to_string(),
        value: None,
        data_type: None,
        error: Some(error),
    }
}

/// What [`S7PlusDriver`]'s accessors read without waiting for the request in flight (a browse, a reconnect):
/// published by the session after every request.
pub(crate) struct S7PlusFacts {
    tree: Option<Arc<SymbolTree>>,
    tree_generation: u64,
    name: Option<String>,
    firmware: Option<String>,
    socket_timeout: Option<Duration>,
}

impl Protocol for S7Plus {
    type Facts = S7PlusFacts;

    fn facts(&self, _: Option<&S7PlusFacts>) -> S7PlusFacts {
        S7PlusFacts {
            tree: self.tree.clone(),
            tree_generation: self.tree_generation,
            name: self.info.name.clone(),
            firmware: self.info.firmware.clone(),
            socket_timeout: self.options.socket_timeout,
        }
    }

    fn endpoint(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    fn open(&mut self) -> Result<bool> {
        if self.link.is_some() {
            return Ok(true);
        }
        let init = self.options.init_tags;
        self.connect(|_| init)
    }

    /// A whole new link; the symbol table is kept unless it is stale or the ServerSessionVersion changed.
    fn reopen(&mut self) -> Result<bool> {
        if self.link.is_some() {
            return Ok(true);
        }
        let init = self.options.init_tags;
        self.connect(|p| match &p.tree {
            None => init,
            Some(_) => p.stale || p.session_version != p.browsed_version,
        })
    }

    fn close(&mut self) -> Result<()> {
        match self.link.take() {
            Some(link) => {
                self.up.store(false, Ordering::SeqCst);
                link.close()
            }
            None => Ok(()),
        }
    }

    fn drop_link(&mut self) {
        self.set_link(None);
    }

    fn connected(&self) -> bool {
        self.link.is_some()
    }

    fn read(&mut self, tags: &[&str]) -> Result<Vec<TagResult>> {
        self.read_tags(tags)
    }

    fn write(&mut self, items: &[(&str, Value)]) -> Result<Vec<TagResult>> {
        self.write_tags(items)
    }

    /// The protection-level read (spec 10.6); its value is ignored.
    fn keep_alive(&mut self) -> Result<()> {
        let session = self.link.as_ref().ok_or_else(not_connected)?.session;
        self.io(|l| l.get_var(session, ids::ATTR_PROTECTION_LEVEL))
            .map(|_| ())
    }

    fn attach_traffic(&mut self, traffic: Arc<Traffic>) {
        self.traffic = traffic;
    }
}

/// Splits `host` or `host:port`.
fn split_path(path: &str) -> Result<(String, u16)> {
    let path = path.trim();
    let bad = || {
        Error::request(format!(
            "Invalid S7comm-plus path {path:?}: expected host or host:port"
        ))
    };
    if path.is_empty() {
        return Err(bad());
    }
    match path.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() => {
            Ok((host.to_string(), port.parse().map_err(|_| bad())?))
        }
        Some(_) => Err(bad()),
        None => Ok((path.to_string(), DEFAULT_PORT)),
    }
}

/// A driver for Siemens S7-1500 / S7-1200 CPUs over S7comm-plus with TLS (secure PG/HMI communication,
/// S7-1500 firmware 2.9 and later, S7-1200 4.5 and later).
///
/// Every call runs on the driver's [session](crate::session) thread, in queue order; concurrent reads are
/// merged into one request list. A driver from [`new`](Self::new) reconnects in the background and keeps the
/// link alive. Tag names are TIA style: `Line1.Conveyor.Speed`, `Line1.Items[3]`, PLC tags by their bare name;
/// quotes around a segment are accepted. A multi-dimensional array reads and writes whole (flat, last index
/// fastest) or element by element (`Line1.Grid[2,5]`).
///
/// Open, read, write, subscribe and the connection state are the [`Driver`](crate::Driver) trait's
/// (`use ciplink::prelude::*;`). **Open** connects, creates a session, reads the limits and the CPU name and
/// browses (unless `init_tags` is false); Ok(false) if the target refused the COTP connection. **Reads**: a name
/// that does not resolve or an item the PLC refuses is that tag's error; a request the PLC refuses whole fails
/// each of its tags and keeps the link. An item refused because the program changed is browsed and sent again.
/// **Writes**: a value that does not fit is that item's `BadValue`. A whole structure (or one element of an array of
/// them) takes a [`Value::Struct`] with every member and is read first. Timers, FB instances, whole arrays of
/// structures, whole BOOL arrays and whole arrays of STRING, WSTRING, DATE_AND_TIME or DTL are refused
/// (`BadRequest`): write their members or elements.
pub struct S7PlusDriver {
    session: Session<S7Plus>,
    up: Arc<AtomicBool>,
    fingerprint: SeenFingerprint,
    host: String,
    port: u16,
}

impl S7PlusDriver {
    /// A driver for `path` (`host` or `host:port`, default port 102); not connected until
    /// [`open`](crate::Driver::open). Reconnects and keeps alive ([`S7PlusOptions::default_session`]). A malformed
    /// `tls_fingerprint` is a RequestError.
    pub fn new(path: &str, options: S7PlusOptions) -> Result<Self> {
        Self::with_session(path, options, S7PlusOptions::default_session())
    }

    /// A driver with explicit session options.
    pub fn with_session(
        path: &str,
        options: S7PlusOptions,
        session: SessionOptions,
    ) -> Result<Self> {
        let (host, port) = split_path(path)?;
        let pin = options
            .tls_fingerprint
            .as_deref()
            .map(tls::parse_fingerprint)
            .transpose()?;
        let state = S7Plus::new(host.clone(), port, options, pin);
        let up = Arc::clone(&state.up);
        let fingerprint = Arc::clone(&state.fingerprint);
        Ok(S7PlusDriver {
            session: Session::new(state, session),
            up,
            fingerprint,
            host,
            port,
        })
    }

    fn run<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut S7Plus) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        self.session.call(f).wait()
    }

    /// Top-level tags: every data block and every PLC tag of the I, Q and M areas, in browse order. Empty
    /// before the first browse. As of the latest request: never waits for I/O (a browse or a reconnect).
    pub fn tags(&self) -> IndexMap<String, S7Tag> {
        self.session
            .facts()
            .tree
            .as_ref()
            .map(|t| t.tags())
            .unwrap_or_default()
    }

    /// The structure types the tags use (UDTs, STRUCT members, FB interfaces, system types), by type name.
    /// Never waits for I/O.
    pub fn data_types(&self) -> IndexMap<String, S7Type> {
        self.session
            .facts()
            .tree
            .as_ref()
            .map(|t| t.data_types())
            .unwrap_or_default()
    }

    /// Every symbol as a flat list: members of structures and arrays of structures expanded, elementary arrays
    /// and system types (DTL, IEC timers) as one entry. Browses first if needed.
    pub fn tag_list(&self) -> Result<Vec<S7Symbol>> {
        self.run(|p| Ok(p.tree()?.symbols()))
    }

    /// One name resolved: type, dims, access sequence, CRC, HMI flags. Browses first if needed.
    pub fn get_tag_info(&self, name: &str) -> Result<S7Symbol> {
        let name = name.to_string();
        self.run(move |p| {
            let tree = p.tree_for(&[&name])?;
            let a = p
                .resolve(&tree, &name)
                .map_err(|e| Error::request_kind(e.message, e.kind))?;
            Ok(tree.symbol(&name, &a))
        })
    }

    /// Browses again now and returns whether the table changed.
    pub fn refresh_tags(&self) -> Result<bool> {
        self.run(|p| {
            if p.link.is_none() {
                return Err(not_connected());
            }
            p.browse()
        })
    }

    /// The number of browses whose result differed (0 before the first browse); a change means the tags or
    /// types changed. Never waits for I/O.
    pub fn tags_version(&self) -> u64 {
        self.session.facts().tree_generation
    }

    /// CPU name, order number, serial number, hardware and firmware versions, TIA version, project name and
    /// protection level.
    pub fn get_plc_info(&self) -> Result<CpuInfo> {
        self.run(S7Plus::plc_info)
    }

    /// The PLC (station) name read at open; None before. Never waits for I/O.
    pub fn name(&self) -> Option<String> {
        self.session.facts().name.clone()
    }

    /// `"AB:CD:..."` of the certificate presented at the latest handshake (accepted or refused by the pin),
    /// None before one.
    pub fn certificate_fingerprint(&self) -> Option<String> {
        self.fingerprint
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(tls::format_fingerprint)
    }

    /// The socket timeout. Never waits for I/O.
    pub fn socket_timeout(&self) -> Option<Duration> {
        self.session.facts().socket_timeout
    }

    /// Sets the socket timeout, of the open link too.
    pub fn set_socket_timeout(&self, timeout: Option<Duration>) -> Result<()> {
        self.run(move |p| {
            p.options.socket_timeout = timeout;
            match &p.link {
                Some(link) => link.set_timeout(timeout),
                None => Ok(()),
            }
        })
    }
}

impl crate::Driver for S7PlusDriver {
    fn session(&self) -> &dyn crate::driver::SessionCore {
        &self.session
    }

    fn connected(&self) -> bool {
        self.up.load(Ordering::SeqCst)
    }
}

impl fmt::Display for S7PlusDriver {
    /// Never waits for I/O.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let facts = self.session.facts();
        write!(
            f,
            "S7PlusDriver({}:{}, {}, {})",
            self.host,
            self.port,
            facts.name.as_deref().unwrap_or("None"),
            facts.firmware.as_deref().unwrap_or("None")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prelude::*;

    #[test]
    fn paths_split_into_host_and_port() {
        assert_eq!(
            split_path("10.0.0.5").expect("host"),
            ("10.0.0.5".into(), 102)
        );
        assert_eq!(split_path("plc:1102").expect("port"), ("plc".into(), 1102));
        assert!(split_path("").is_err());
        assert!(split_path(":102").is_err());
        assert!(split_path("plc:x").is_err());
    }

    #[test]
    fn a_whole_structure_must_come_back_as_a_packed_value_of_its_type() {
        let tree = browse::tests::sample_tree();
        let a = tree.resolve("Line1.Conveyor").expect("struct");
        assert_eq!(a.item.crc, 0);
        let rid = a.leaf.layout.relation.expect("relation");
        let timestamp = tree.types[&rid].timestamp;
        let packed = |id, timestamp| {
            WireValue::scalar(Scalar::Struct(Box::new(Struct::Packed {
                id,
                timestamp,
                flags: 2,
                element_size: None,
                data: vec![0; 8],
            })))
        };
        assert!(!other_type(&tree, &a, &packed(rid, timestamp)));
        assert!(
            other_type(&tree, &a, &packed(rid, timestamp + 1)),
            "interface changed"
        );
        assert!(
            other_type(&tree, &a, &packed(rid + 1, timestamp)),
            "another type"
        );
        // after a download the old address may name a scalar member
        assert!(other_type(
            &tree,
            &a,
            &WireValue::scalar(Scalar::Bool(true))
        ));
        // a member with its own CRC is the PLC's to check
        let speed = tree.resolve("Line1.Conveyor.Speed").expect("member");
        assert!(!other_type(
            &tree,
            &speed,
            &WireValue::scalar(Scalar::Bool(true))
        ));
    }

    #[test]
    fn item_errors_classify_by_their_low_16_bits() {
        assert_eq!(item_error(0x814E_8800_0962_FF01).kind, ErrorKind::NotFound);
        assert_eq!(item_error(0x814E_8D00_0641_FFC3).kind, ErrorKind::NotFound);
        assert_eq!(
            item_error(0x8009_8900_12C9_FFEF).kind,
            ErrorKind::TableChanged
        );
        let other = item_error(0x8000_0000_0000_FFFE);
        assert_eq!(other.kind, ErrorKind::Device);
        assert!(other.message.contains("0x800000000000FFFE"));
        assert!(program_changed(0x8009_8900_12C9_FFEF) && !program_changed(0x814E_8D00_0641_FFC3));
    }

    #[test]
    fn a_malformed_pin_fails_new() {
        let options = S7PlusOptions {
            tls_fingerprint: Some("AB:CD".into()),
            ..S7PlusOptions::default()
        };
        assert!(matches!(
            S7PlusDriver::new("127.0.0.1", options),
            Err(Error::Request { .. })
        ));
    }

    #[test]
    fn a_reply_item_number_outside_the_request_is_a_comm_error() {
        let mut state = S7Plus::new("plc".into(), DEFAULT_PORT, S7PlusOptions::default(), None);
        assert_eq!(state.reply_index(3, 1).expect("first"), 0);
        assert_eq!(state.reply_index(3, 3).expect("last"), 2);
        for n in [0, 4] {
            assert!(matches!(state.reply_index(3, n), Err(Error::Comm { .. })));
        }
    }

    #[test]
    fn the_resolved_cache_starts_over_when_full() {
        let tree = crate::s7plus::browse::tests::sample_tree();
        let mut state = S7Plus::new("plc".into(), DEFAULT_PORT, S7PlusOptions::default(), None);
        state.resolved_cap = 3;
        for i in 1..=10 {
            state
                .resolve(&tree, &format!("Line1.Items[{i}]"))
                .expect("item");
            assert!(state.resolved.len() <= 3);
        }
        assert!(state.resolved.contains_key("Line1.Items[10]"));
    }

    #[test]
    fn firmware_from_the_session_version() {
        let version: Vec<u8> = {
            let s = "0017 0000013a 823f 0015 1a 313b36455337203558582d58585858582d584142303b56332e31 00";
            let s: String = s.chars().filter(char::is_ascii_hexdigit).collect();
            (0..s.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex"))
                .collect()
        };
        assert_eq!(session_firmware(&version).as_deref(), Some("V3.1"));
    }

    use super::super::fake::{FakePlc, LID_MISSING};
    use super::super::pdu::function;
    use crate::session::ConnectionEvent;

    fn driver(plc: &FakePlc, session: SessionOptions, pin: Option<String>) -> S7PlusDriver {
        let options = S7PlusOptions {
            socket_timeout: Some(Duration::from_secs(5)),
            init_tags: true,
            tls_fingerprint: pin,
        };
        S7PlusDriver::with_session(&format!("127.0.0.1:{}", plc.port), options, session)
            .expect("driver")
    }

    fn count(plc: &FakePlc, f: u16) -> usize {
        plc.lock().functions.iter().filter(|&&x| x == f).count()
    }

    fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
        for _ in 0..200 {
            if f() {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("timed out waiting for {what}");
    }

    #[test]
    fn open_browse_read_write_and_close() {
        let plc = FakePlc::start();
        let d = driver(&plc, SessionOptions::off(), None);
        assert!(d.open().expect("open"));
        assert!(d.connected());
        assert_eq!(d.name().as_deref(), Some("PLC_Line1"));
        assert_eq!(
            d.certificate_fingerprint(),
            Some(tls::format_fingerprint(&plc.fingerprint))
        );
        let r = d
            .read(&[
                "Line1.Conveyor.Speed",
                "Line1.Count",
                "StartButton",
                "Nope",
                "Line1.Items[5]",
            ])
            .expect("read");
        assert_eq!(r[0].value, Some(Value::Real(1.5)));
        assert_eq!(r[0].data_type.as_deref(), Some("REAL"));
        assert_eq!(r[1].value, Some(Value::DInt(-300)));
        assert_eq!(r[2].value, Some(Value::Bool(false)));
        assert_eq!(r[3].error_kind(), Some(ErrorKind::NotFound));
        assert_eq!(r[4].value, Some(Value::UInt(5)));
        let w = d
            .write(&[
                ("Line1.Count", Value::DInt(42)),
                ("Line1.Count", Value::Real(1.0)),
            ])
            .expect("write");
        assert!(w[0].is_ok());
        assert_eq!(w[1].error_kind(), Some(ErrorKind::BadValue));
        assert_eq!(
            d.read(&["Line1.Count"]).expect("read")[0].value,
            Some(Value::DInt(42))
        );
        assert_eq!(
            count(&plc, function::SET_MULTI_VARIABLES),
            2,
            "setup + one write"
        );
        let tags = d.tags();
        assert_eq!(
            tags.keys().collect::<Vec<_>>(),
            vec!["Line1", "StartButton"]
        );
        assert!(d.data_types().contains_key("DTL"));
        let list = d.tag_list().expect("tag list");
        assert!(
            list.iter()
                .any(|s| s.name == "Line1.Conveyor.Speed" && s.access == "8A0E0005.A.B")
        );
        let info = d.get_tag_info("Line1.Conveyor.Speed").expect("info");
        assert_eq!(info.crc, 0x6E44_A73A);
        assert!(matches!(
            d.get_tag_info("Nope"),
            Err(Error::Request {
                kind: Some(ErrorKind::NotFound),
                ..
            })
        ));
        let cpu = d.get_plc_info().expect("cpu");
        assert_eq!(cpu.order_number.as_deref(), Some("6ES7 5XX-XXXXX-XAB0"));
        assert_eq!(cpu.serial_number.as_deref(), Some("SVPX0000000000AB"));
        assert_eq!(cpu.hardware_version, Some(4));
        assert_eq!(cpu.firmware.as_deref(), Some("V3.1.3"));
        assert_eq!(cpu.engineering_version.as_deref(), Some("19.0.0.0"));
        assert_eq!(cpu.project.as_deref(), Some("Demo line"));
        assert_eq!(cpu.protection_level, Some(0));
        assert_eq!((cpu.max_read, cpu.max_write), (100, 100));
        assert!(d.to_string().contains("PLC_Line1"));
        assert!(!d.refresh_tags().expect("refresh"), "unchanged");
        assert_eq!(d.tags_version(), 1);
        d.close().expect("close");
        assert!(!d.connected());
        wait_for("DeleteObject", || count(&plc, function::DELETE_OBJECT) == 1);
    }

    #[test]
    fn reads_are_split_by_the_read_limit() {
        let plc = FakePlc::start();
        let d = driver(&plc, SessionOptions::off(), None);
        d.open().expect("open");
        plc.lock().read_sizes.clear();
        let names: Vec<String> = (0..250).map(|i| format!("Line1.Items[{i}]")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let r = d.read(&refs).expect("read");
        assert_eq!(r.len(), 250);
        assert_eq!(r[249].value, Some(Value::UInt(249)));
        assert_eq!(plc.lock().read_sizes, vec![100, 100, 50]);
    }

    #[test]
    fn the_pin_must_match_and_the_fingerprint_is_exposed_either_way() {
        let plc = FakePlc::start();
        let right = tls::format_fingerprint(&plc.fingerprint)
            .to_lowercase()
            .replace(':', " ");
        let d = driver(&plc, SessionOptions::off(), Some(right));
        assert!(d.open().expect("pinned open"));
        d.close().expect("close");
        let d = driver(&plc, SessionOptions::off(), Some("00".repeat(32)));
        let err = d.open().expect_err("wrong pin");
        assert!(
            matches!(&err, Error::Comm { message: m, .. } if m.contains("does not match")),
            "{err}"
        );
        assert_eq!(
            d.certificate_fingerprint(),
            Some(tls::format_fingerprint(&plc.fingerprint))
        );
        assert!(!d.connected());
    }

    #[test]
    fn a_refused_connection_opens_false() {
        let plc = FakePlc::start();
        plc.lock().refuse = true;
        let d = driver(&plc, SessionOptions::off(), None);
        assert!(!d.open().expect("open"));
        assert!(!d.connected());
    }

    #[test]
    fn a_cpu_that_refuses_element_crcs_falls_back_to_reading_them_unchecked() {
        let plc = FakePlc::start();
        let d = driver(&plc, SessionOptions::off(), None);
        d.open().expect("open");
        plc.lock().refuse_element_crcs = true;
        let explores = count(&plc, function::EXPLORE);
        let r = d.read(&["Line1.Items[5]"]).expect("read");
        assert_eq!(r[0].value, Some(Value::UInt(5)), "{:?}", r[0].error);
        assert_eq!(count(&plc, function::EXPLORE), explores + 2, "one browse");
        // from now on sent with CRC 0: no more browses, writes too
        let r = d.read(&["Line1.Items[5]"]).expect("read");
        assert_eq!(r[0].value, Some(Value::UInt(5)), "{:?}", r[0].error);
        let w = d
            .write(&[("Line1.Items[5]", Value::UInt(7))])
            .expect("write");
        assert!(w[0].is_ok(), "{:?}", w[0].error);
        assert_eq!(count(&plc, function::EXPLORE), explores + 2);
        // other elements keep their check
        let r = d.read(&["Line1.Items[6]"]).expect("read");
        assert_eq!(
            r[0].error_kind(),
            Some(ErrorKind::TableChanged),
            "not due again yet"
        );
    }

    #[test]
    fn a_request_the_plc_refuses_whole_fails_its_tags_and_keeps_the_link() {
        let plc = FakePlc::start();
        let d = driver(&plc, SessionOptions::off(), None);
        d.open().expect("open");
        let connections = plc.lock().connections;
        plc.lock().refuse_requests = true;
        let r = d.read(&["Line1.Count", "Line1.Items[2]"]).expect("read");
        assert!(
            r.iter().all(|r| r.error_kind() == Some(ErrorKind::Device)),
            "{r:?}"
        );
        let w = d.write(&[("Line1.Count", Value::DInt(1))]).expect("write");
        assert_eq!(w[0].error_kind(), Some(ErrorKind::Device));
        assert!(
            w[0].error
                .as_ref()
                .is_some_and(|e| e.message.contains("return value"))
        );
        plc.lock().refuse_requests = false;
        let r = d.read(&["Line1.Count"]).expect("read");
        assert!(r[0].is_ok(), "{:?}", r[0].error);
        assert_eq!(plc.lock().connections, connections, "no reconnect");
    }

    #[test]
    fn a_program_change_heals_a_read_with_one_browse() {
        let plc = FakePlc::start();
        let d = driver(&plc, SessionOptions::off(), None);
        d.open().expect("open");
        let explores = count(&plc, function::EXPLORE);
        plc.lock().change_crc("Count");
        let r = d
            .read(&["Line1.Count", "Line1.Conveyor.Speed"])
            .expect("read");
        assert_eq!(r[0].value, Some(Value::DInt(-300)), "{:?}", r[0].error);
        assert_eq!(count(&plc, function::EXPLORE), explores + 2, "one browse");
        assert_eq!(d.tags_version(), 2);
        // a second change within a minute is not browsed again: the item reports it
        plc.lock().change_crc("Count");
        let r = d.read(&["Line1.Count"]).expect("read");
        assert_eq!(r[0].error_kind(), Some(ErrorKind::TableChanged));
    }

    /// DB 6 "Std", a standard block: `skip` bytes, then `Axes`, 2 structures of { Pos INT; Ready BOOL }.
    fn standard_block(plc: &FakePlc, skip: u32, stamp: u64, bytes: &[u8]) {
        use super::super::browse::tests::{element, type_object};
        use super::super::codec::Blob;
        const HMI: u16 = 0x0A00;
        let mut axes = element(
            "Axes",
            9,
            sdt::STRUCT,
            13,
            HMI,
            &[0, skip, skip, 0, 2, 4, 4, 0x9101_0001],
        );
        axes.1.bit_info = 0x08;
        let mut state = plc.lock();
        state
            .types
            .retain(|t| ![0x9101_0001, 0x9200_0006].contains(&t.rid));
        state.types.push(type_object(
            0x9101_0001,
            "",
            7,
            vec![
                element("Pos", 9, sdt::INT, 1, HMI, &[0, 0]),
                element("Ready", 10, sdt::BOOL, 1, HMI, &[2, 2]),
            ],
        ));
        state
            .types
            .push(type_object(0x9200_0006, "", stamp, vec![axes]));
        state.dbs.retain(|d| d.1 != 6);
        state.dbs.push(("Std".into(), 6, 0x9200_0006));
        state
            .values
            .insert("8A0E0006.6".into(), WireValue::scalar(Scalar::ULInt(stamp)));
        state.values.insert(
            format!("8A0E0006.3.{skip:X}.8"),
            WireValue::scalar(Scalar::Blob(Blob {
                root: 0,
                extra: None,
                data: bytes.to_vec(),
            })),
        );
        state.recompute_crcs();
    }

    fn positions(r: &TagResult) -> Vec<Value> {
        let Some(Value::Array(axes)) = &r.value else {
            panic!("{:?}", r.error)
        };
        axes.iter()
            .map(|a| match a {
                Value::Struct(m) => m["Pos"].clone(),
                other => panic!("{other:?}"),
            })
            .collect()
    }

    #[test]
    fn a_struct_array_of_a_standard_block_is_read_as_bytes_and_a_new_layout_is_noticed() {
        let plc = FakePlc::start();
        standard_block(&plc, 0, 50, &[0, 7, 1, 0, 0, 8, 0, 0]);
        let d = driver(&plc, SessionOptions::off(), None);
        d.open().expect("open");
        let r = d.read(&["Std.Axes", "Line1.Count"]).expect("read");
        assert_eq!(positions(&r[0]), [Value::Int(7), Value::Int(8)]);
        assert_eq!(r[1].value, Some(Value::DInt(-300)));
        // the block moves the array by 2 bytes; the old range still answers, with other data in it
        standard_block(&plc, 2, 51, &[0, 7, 1, 0, 0, 8, 0, 0]);
        let r = d.read(&["Std.Axes"]).expect("read");
        assert_eq!(positions(&r[0]), [Value::Int(7), Value::Int(8)]);
        assert_eq!(d.tags_version(), 2, "browsed again");
        assert_eq!(plc.lock().connections, 1, "on the same link");
        // a second change within a minute is not browsed again: an error, never the bytes of the old layout
        standard_block(&plc, 4, 52, &[0, 7, 1, 0, 0, 8, 0, 0]);
        let r = d.read(&["Std.Axes"]).expect("read");
        assert_eq!(r[0].value, None);
        assert_eq!(r[0].error_kind(), Some(ErrorKind::TableChanged));
    }

    #[test]
    fn a_standard_block_whose_timestamp_never_matches_is_not_read_as_bytes() {
        let plc = FakePlc::start();
        standard_block(&plc, 0, 50, &[0, 7, 1, 0, 0, 8, 0, 0]);
        let other = WireValue::scalar(Scalar::ULInt(1));
        plc.lock().values.insert("8A0E0006.6".into(), other);
        for i in 0..2u8 {
            let element = Struct::Packed {
                id: 0x9101_0001,
                timestamp: 7,
                flags: 3,
                element_size: None,
                data: vec![0, 20 + i, 0, 0],
            };
            plc.lock().values.insert(
                format!("8A0E0006.9.{i}"),
                WireValue::scalar(Scalar::Struct(Box::new(element))),
            );
        }
        let d = driver(&plc, SessionOptions::off(), None);
        d.open().expect("open");
        for _ in 0..2 {
            let r = d.read(&["Std.Axes"]).expect("read");
            assert_eq!(positions(&r[0]), [Value::Int(20), Value::Int(21)]);
        }
    }

    #[test]
    fn a_write_after_a_program_change_browses_and_is_sent_again() {
        let plc = FakePlc::start();
        let d = driver(&plc, SessionOptions::off(), None);
        d.open().expect("open");
        plc.lock().change_crc("Count");
        let explores = count(&plc, function::EXPLORE);
        let w = d.write(&[("Line1.Count", Value::DInt(1))]).expect("write");
        assert!(w[0].is_ok(), "{:?}", w[0].error);
        assert_eq!(count(&plc, function::EXPLORE), explores + 2, "one browse");
        assert_eq!(d.tags_version(), 2);
        // a second change within a minute is not browsed again: the item reports it, the next request browses
        plc.lock().change_crc("Count");
        let w = d.write(&[("Line1.Count", Value::DInt(1))]).expect("write");
        assert_eq!(w[0].error_kind(), Some(ErrorKind::TableChanged));
        let w = d.write(&[("Line1.Count", Value::DInt(1))]).expect("write");
        assert!(w[0].is_ok(), "{:?}", w[0].error);
        plc.lock().values.remove("8A0E0005.C");
        let r = d.read(&["Line1.Count"]).expect("read");
        let message = r[0]
            .error
            .as_ref()
            .map(|e| e.message.clone())
            .unwrap_or_default();
        assert!(
            message.contains(&format!("{LID_MISSING:016X}")),
            "{message}"
        );
    }

    #[test]
    fn accessors_answer_while_a_browse_is_in_flight() {
        let plc = FakePlc::start();
        let d = Arc::new(driver(&plc, SessionOptions::off(), None));
        d.open().expect("open");
        let tags = d.tags();
        assert!(!tags.is_empty());
        let (arrived_tx, arrived) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel();
        plc.lock().hold_explore = Some((arrived_tx, release_rx));
        let browsing = {
            let d = Arc::clone(&d);
            std::thread::spawn(move || d.refresh_tags())
        };
        arrived
            .recv_timeout(Duration::from_secs(5))
            .expect("the browse is held");
        // the session thread holds the state in the browse: every accessor still answers
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let d = Arc::clone(&d);
            std::thread::spawn(move || {
                let _ = tx.send((
                    d.tags().len(),
                    d.data_types().len(),
                    d.tags_version(),
                    d.name(),
                    d.socket_timeout(),
                    d.to_string(),
                ));
            });
        }
        let (count, _, version, _, timeout, text) = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("accessors did not wait for the browse");
        assert_eq!(count, tags.len());
        assert_eq!(version, d.tags_version());
        assert_eq!(timeout, Some(Duration::from_secs(5)));
        assert!(text.starts_with("S7PlusDriver(127.0.0.1:"), "{text}");
        release.send(()).expect("release");
        assert!(
            !browsing.join().expect("join").expect("browse"),
            "unchanged"
        );
        d.close().expect("close");
    }

    #[test]
    fn a_lost_link_reconnects_without_browsing_again() {
        let plc = FakePlc::start();
        let session = SessionOptions {
            keep_alive: None,
            ..S7PlusOptions::default_session()
        };
        let d = driver(&plc, session, None);
        let events = Arc::new(Mutex::new(Vec::new()));
        let e = Arc::clone(&events);
        d.set_connection_callback(Some(Box::new(move |ev: &ConnectionEvent| {
            e.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(ev.clone());
        })));
        d.open().expect("open");
        let explores = count(&plc, function::EXPLORE);
        plc.lock().drop_after = Some(0);
        let err = d.read(&["Line1.Count"]).expect_err("lost");
        assert!(matches!(err, Error::Comm { .. }));
        wait_for("reconnect", || {
            d.connection_state() == crate::session::ConnectionState::Connected && d.connected()
        });
        let r = d.read(&["Line1.Count"]).expect("read after reconnect");
        assert_eq!(r[0].value, Some(Value::DInt(-300)));
        assert_eq!(
            count(&plc, function::EXPLORE),
            explores,
            "the tree was kept"
        );
        assert_eq!(plc.lock().connections, 2);
        wait_for("events", || {
            let ev = events.lock().unwrap_or_else(PoisonError::into_inner);
            ev.iter()
                .any(|e| matches!(e, ConnectionEvent::Disconnected { .. }))
                && ev.last() == Some(&ConnectionEvent::Connected)
        });
        d.close().expect("close");
    }

    /// Sets the lower bound of the fake's `Items` array (a download that changes its declaration).
    fn set_items_lower_bound(plc: &FakePlc, lower: i32) {
        let mut s = plc.lock();
        for o in &mut s.types {
            let names = o.varnames.clone().unwrap_or_default();
            if let Some(list) = o.vartypes.as_mut() {
                for (e, n) in list.elements.iter_mut().zip(&names) {
                    if n == "Items" {
                        e.offset_info[12..16].copy_from_slice(&lower.to_le_bytes());
                    }
                }
            }
        }
    }

    #[test]
    fn indexed_names_browse_again_after_a_reconnect_that_kept_the_tree() {
        let plc = FakePlc::start();
        let session = SessionOptions {
            keep_alive: None,
            ..S7PlusOptions::default_session()
        };
        let d = driver(&plc, session, None);
        d.open().expect("open");
        assert_eq!(
            d.read(&["Line1.Items[5]"]).expect("read")[0].value,
            Some(Value::UInt(5))
        );
        // ARRAY[0..299] becomes ARRAY[1..300] and the link drops; the session version stays the same
        set_items_lower_bound(&plc, 1);
        plc.lock().drop_after = Some(0);
        assert!(d.read(&["Line1.Count"]).is_err());
        wait_for("reconnect", || d.connected());
        let explores = count(&plc, function::EXPLORE);
        assert_eq!(
            d.read(&["Line1.Count"]).expect("scalar")[0].value,
            Some(Value::DInt(-300))
        );
        assert_eq!(count(&plc, function::EXPLORE), explores, "CRC-protected");
        let r = d.read(&["Line1.Items[5]"]).expect("indexed");
        assert_eq!(r[0].value, Some(Value::UInt(4)), "LID 4 of the new tree");
        assert_eq!(count(&plc, function::EXPLORE), explores + 2, "one browse");
        d.read(&["Line1.Items[6]"]).expect("again");
        assert_eq!(count(&plc, function::EXPLORE), explores + 2, "only once");
        d.close().expect("close");
    }

    #[test]
    fn a_value_too_large_for_one_request_fails_alone() {
        let plc = FakePlc::start();
        let d = driver(&plc, SessionOptions::off(), None);
        d.open().expect("open");
        let big = Value::Array(vec![Value::LReal(1.0); 10_000]);
        let w = d
            .write(&[("Line1.Big", big), ("Line1.Count", Value::DInt(7))])
            .expect("write");
        assert_eq!(w[0].error_kind(), Some(ErrorKind::BadRequest));
        assert!(w[1].is_ok(), "{:?}", w[1].error);
        assert!(d.connected());
        assert_eq!(
            d.read(&["Line1.Count"]).expect("read")[0].value,
            Some(Value::DInt(7))
        );
        assert_eq!(plc.lock().connections, 1, "the link was kept");
    }

    #[test]
    fn refused_system_limits_fall_back_to_100() {
        let plc = FakePlc::start();
        plc.lock().refuse_limits = true;
        plc.lock().max_read = 7;
        let d = driver(&plc, SessionOptions::off(), None);
        assert!(d.open().expect("open"));
        let cpu = d.get_plc_info().expect("cpu");
        assert_eq!((cpu.max_read, cpu.max_write), (100, 100));
        assert_eq!(
            d.read(&["Line1.Count"]).expect("read")[0].value,
            Some(Value::DInt(-300))
        );
        assert_eq!(plc.lock().connections, 1);
    }

    #[test]
    fn keep_alive_requests_go_out_when_idle() {
        let plc = FakePlc::start();
        let session = SessionOptions {
            keep_alive: Some(Duration::from_millis(50)),
            ..SessionOptions::off()
        };
        let d = driver(&plc, session, None);
        d.open().expect("open");
        let before = count(&plc, function::GET_VAR_SUB_STREAMED);
        wait_for("keep-alive", || {
            count(&plc, function::GET_VAR_SUB_STREAMED) >= before + 3
        });
        assert!(d.connected());
    }

    #[test]
    fn requests_before_open_fail_and_lazy_browse_waits_for_the_first_name() {
        let plc = FakePlc::start();
        let d = driver(&plc, SessionOptions::off(), None);
        assert!(matches!(d.read(&["Line1.Count"]), Err(Error::Comm { .. })));
        let options = S7PlusOptions {
            init_tags: false,
            ..S7PlusOptions::default()
        };
        let d = S7PlusDriver::with_session(
            &format!("127.0.0.1:{}", plc.port),
            options,
            SessionOptions::off(),
        )
        .expect("driver");
        let explores = count(&plc, function::EXPLORE);
        d.open().expect("open");
        assert_eq!(count(&plc, function::EXPLORE), explores);
        assert!(d.tags().is_empty());
        assert_eq!(
            d.read(&["Line1.Count"]).expect("read")[0].value,
            Some(Value::DInt(-300))
        );
        assert_eq!(count(&plc, function::EXPLORE), explores + 2);
    }
}
