//! The Logix driver: connection setup, controller info, the tag list upload (symbol lists, structure makeups and
//! templates, batched in multi-service packets), the tag cache file, the AOI probe, lazy tag definitions and the
//! tag table version checks, as the Python `LogixDriver` does them.
//!
//! [`LogixDriver`] is the thread-safe handle; `Logix` is its state behind one mutex, the connection included,
//! so every multi-step operation (an upload, a read with its checks) holds one lock.  The tag list upload
//! (`logix/upload.rs`), the AOI probe (`logix/aoi.rs`), the tag cache file (`logix/cache_file.rs`), the read/write
//! engine (`logix/rw.rs`) and the descriptions (`logix/descriptions.rs`) add `impl` blocks on `Logix` and
//! [`LogixDriver`] using the `pub(crate)` fields and helpers documented here.
//!
//! Parity: the same requests in the same order as the Python driver, with the same sequence counts (a request
//! takes its count when it is built, sent or not, see `Request`), the same packing and the same retries.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use indexmap::IndexMap;

use crate::cip::{CipConnection, CipOptions, GenericMessage, GenericReply, LinkFlags, TagResult};
use crate::codes::{class, general_status, service};
use crate::epath::{LogicalValue, Segment};
use crate::identity::{ListIdentity, ModuleIdentity};
use crate::logix::aoi::{AppliedProbes, add_aoi, add_aoi_under};
use crate::logix::types::{
    DataType, MemberInfo, ModuleInfo, ProgramInfo, PyObj, ScopeInfo, Symbol, TagDef, TagInfo,
    TemplateMakeup, split_tag_name, tag_info, tag_key,
};
use crate::packets::{
    self, Reply, ReplyKind, TAG_TABLE_VERSION_REPLY_SIZE, TAG_TABLE_VERSION_REQUEST_SIZE,
    TAG_TABLE_VERSION_SERVICE, TagTableVersion, parse_multi_service_reply, parse_tag_table_version,
};
use crate::reader::Reader;
use crate::session::{
    ConnectionCallback, ConnectionState, Handle, Protocol, Session, SessionOptions, SessionStats,
    SubscribeOptions, Subscription, Traffic,
};
use crate::status;
use crate::transport::{Connector, tcp_connector};
use crate::types::Elementary;
use crate::value::{py_bytes_repr, py_str_repr};
use crate::{Error, ErrorKind, Result, TagError, Value};

/// First major revision whose tags are requested by symbol instance ID.
pub const MIN_VER_INSTANCE_IDS: u32 = 21;
/// Catalog number prefix of Micro800 controllers.
pub const MICRO800_PREFIX: &str = "2080";
/// Seconds without tag table reloads after one failed or the controller was busy.
pub const RELOAD_BACKOFF: Duration = Duration::from_secs(2);
/// The error of a read or write of an AOI's local tag (refused by the AOI probe).
pub const AOI_LOCAL: &str = "AOI local tag, not externally accessible";

/// Bytes of a multi-service packet request besides its services (used to estimate the packet size).
pub(crate) const MULTISERVICE_READ_OVERHEAD: usize = 10;
/// Bytes of a multi-service reply besides its services: sequence, reply header and service count.
pub(crate) const MULTISERVICE_REPLY_OVERHEAD: usize = 8;
/// General statuses a controller answers the reads of an AOI's locals with: IOI syntax error, permission denied.
pub(crate) const AOI_REFUSED: [u8; 2] = [
    general_status::PATH_SEGMENT_ERROR,
    general_status::PRIVILEGE_VIOLATION,
];

// ------------------------------------------------------------------------------------------------ options

/// Options of a [`LogixDriver`]. JSON: an object of these fields with the [`CipOptions`] fields in it (not
/// under `cip`), missing ones default.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct LogixOptions {
    /// Upload the tag definitions on connect (ignored with `lazy_tags`). Default true.
    pub init_tags: bool,
    /// With `init_tags`, upload the program-scoped tags too. Default true.
    pub init_program_tags: bool,
    /// Only tags whose name (without `Program:X.`) starts with this prefix are kept. Default empty.
    pub tag_namespace_filter: String,
    /// Skip the upload on connect and resolve tag definitions at their first use. Default false.
    pub lazy_tags: bool,
    /// File keeping the tag list between connections (see [`tag_cache`](crate::logix::tag_cache)): a connect
    /// at an unchanged tag table version uploads nothing, and the templates of an unchanged symbol list are not
    /// read again.
    pub tag_cache_file: Option<PathBuf>,
    /// Connection options.
    #[serde(flatten)]
    pub cip: CipOptions,
}

impl Default for LogixOptions {
    fn default() -> Self {
        LogixOptions {
            init_tags: true,
            init_program_tags: true,
            tag_namespace_filter: String::new(),
            lazy_tags: false,
            tag_cache_file: None,
            cip: CipOptions::default(),
        }
    }
}

// ------------------------------------------------------------------------------------------------ public types

/// The result of probing an AOI type: whether a whole instance can be read, and which members can.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AoiProbe {
    /// The read of a whole instance was not refused.
    pub whole_read: bool,
    /// Members whose read was not refused, in template order.
    pub readable: Vec<String>,
    /// Members refused (0x04 IOI syntax error or 0x0F permission denied): local tags.
    pub refused: Vec<String>,
}

impl AoiProbe {
    /// The probe as the Python driver's dict (`data_type['aoi']`).
    pub fn to_py(&self) -> PyObj {
        let list =
            |items: &[String]| PyObj::List(items.iter().map(|s| PyObj::Str(s.clone())).collect());
        PyObj::Dict(vec![
            (
                PyObj::Str("whole_read".into()),
                PyObj::Bool(self.whole_read),
            ),
            (PyObj::Str("readable".into()), list(&self.readable)),
            (PyObj::Str("refused".into()), list(&self.refused)),
        ])
    }
}

/// The identity read by [`LogixDriver::get_plc_info`] and its keyswitch position. JSON: the identity's keys
/// (see [`ModuleIdentity`]) and `keyswitch`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct PlcInfo {
    /// The Identity Object attributes.
    #[serde(flatten)]
    pub identity: ModuleIdentity,
    /// Keyswitch position decoded from the status word, e.g. `"REMOTE RUN"`.
    pub keyswitch: String,
}

/// What a [`LogixDriver`] knows about its controller (the Python driver's `info` dict): the identity and keyswitch
/// read on connect (or by [`get_plc_info`](LogixDriver::get_plc_info)), the program name, and the programs, tasks
/// and I/O modules found by the tag list uploads. A field is None until it is read.
///
/// JSON: an object with the identity's keys (`vendor`, `product_type`, `product_code`, `revision`, `status`,
/// `serial`, `product_name`, see [`ModuleIdentity`]), `keyswitch`, `name`, `programs` (`{name: {"instance_id",
/// "routines"}}`), `tasks` (`{name: {"instance_id"}}`) and `modules` (`{name: {"slots": {slot: {"types"}}, "types"
/// or "__UNKNOWN__": [...]}}`), in that order, each only when known.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ControllerInfo {
    /// The Identity Object attributes.
    pub identity: Option<ModuleIdentity>,
    /// Keyswitch position decoded from the identity's status word, e.g. `"REMOTE RUN"`.
    pub keyswitch: Option<String>,
    /// The program name (`get_plc_name`).
    pub name: Option<String>,
    /// Programs by name.
    pub programs: Option<IndexMap<String, ProgramInfo>>,
    /// Task instance ids by task name.
    pub tasks: Option<IndexMap<String, u32>>,
    /// I/O modules by name.
    pub modules: Option<IndexMap<String, ModuleInfo>>,
}

impl ControllerInfo {
    /// The serial number, None before `get_plc_info`.
    pub fn serial(&self) -> Option<&str> {
        self.identity.as_ref().map(|i| i.serial.as_str())
    }

    /// The major revision, None before `get_plc_info`.
    pub fn revision_major(&self) -> Option<u8> {
        self.identity.as_ref().map(|i| i.revision.major)
    }

    /// Makes sure `programs`, `tasks` and `modules` exist, emptying them all if `reset`.
    pub(super) fn ensure_scope(&mut self, reset: bool) {
        if reset || self.programs.is_none() {
            self.programs = Some(IndexMap::new());
        }
        if reset || self.tasks.is_none() {
            self.tasks = Some(IndexMap::new());
        }
        if reset || self.modules.is_none() {
            self.modules = Some(IndexMap::new());
        }
    }

    /// Takes the programs, tasks and modules out (empty when absent), to be put back with
    /// [`put_scope`](Self::put_scope).
    pub(super) fn take_scope(&mut self) -> ScopeInfo {
        ScopeInfo {
            programs: self.programs.take().unwrap_or_default(),
            tasks: self.tasks.take().unwrap_or_default(),
            modules: self.modules.take().unwrap_or_default(),
        }
    }

    pub(super) fn put_scope(&mut self, scope: ScopeInfo) {
        self.programs = Some(scope.programs);
        self.tasks = Some(scope.tasks);
        self.modules = Some(scope.modules);
    }
}

impl serde::Serialize for ControllerInfo {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        struct Program<'a>(&'a ProgramInfo);
        impl serde::Serialize for Program<'_> {
            fn serialize<S: serde::Serializer>(
                &self,
                s: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                let mut m = s.serialize_map(Some(2))?;
                m.serialize_entry("instance_id", &self.0.instance_id)?;
                m.serialize_entry("routines", &self.0.routines)?;
                m.end()
            }
        }
        struct Module<'a>(&'a ModuleInfo);
        impl serde::Serialize for Module<'_> {
            fn serialize<S: serde::Serializer>(
                &self,
                s: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                let mut m = s.serialize_map(None)?;
                let slots: IndexMap<u64, IndexMap<&str, &Vec<String>>> = self
                    .0
                    .slots
                    .iter()
                    .map(|(slot, types)| (*slot, IndexMap::from([("types", types)])))
                    .collect();
                m.serialize_entry("slots", &slots)?;
                for (k, v) in &self.0.lists {
                    m.serialize_entry(k, v)?;
                }
                m.end()
            }
        }
        let mut m = s.serialize_map(None)?;
        if let Some(id) = &self.identity {
            m.serialize_entry("vendor", &id.vendor)?;
            m.serialize_entry("product_type", &id.product_type)?;
            m.serialize_entry("product_code", &id.product_code)?;
            m.serialize_entry("revision", &id.revision)?;
            m.serialize_entry("status", &Value::Bytes(id.status.to_vec()))?;
            m.serialize_entry("serial", &id.serial)?;
            m.serialize_entry("product_name", &id.product_name)?;
        }
        if let Some(k) = &self.keyswitch {
            m.serialize_entry("keyswitch", k)?;
        }
        if let Some(name) = &self.name {
            m.serialize_entry("name", name)?;
        }
        if let Some(programs) = &self.programs {
            let p: IndexMap<&String, Program<'_>> =
                programs.iter().map(|(k, v)| (k, Program(v))).collect();
            m.serialize_entry("programs", &p)?;
        }
        if let Some(tasks) = &self.tasks {
            let t: IndexMap<&String, IndexMap<&str, u32>> = tasks
                .iter()
                .map(|(k, id)| (k, IndexMap::from([("instance_id", *id)])))
                .collect();
            m.serialize_entry("tasks", &t)?;
        }
        if let Some(modules) = &self.modules {
            let md: IndexMap<&String, Module<'_>> =
                modules.iter().map(|(k, v)| (k, Module(v))).collect();
            m.serialize_entry("modules", &md)?;
        }
        m.end()
    }
}

/// The tag definitions of a [`LogixDriver`] at one moment (see [`LogixDriver::definitions`]).
#[derive(Clone, Debug)]
pub struct Definitions {
    /// The [`LogixDriver::definitions_version`] they were taken at.
    pub version: u64,
    /// Changes when the tag definitions are replaced (an upload, shared tags), not when tags are added to them
    /// (lazy loads, which only append).
    pub tags_generation: u64,
    /// Where `tags` starts in the driver's tag definitions: 0, or the count of tags a binding already has
    /// (see [`LogixDriver::definitions_since`]).
    pub tags_from: usize,
    /// Tag definitions by name, in upload order (from `tags_from` on).
    pub tags: IndexMap<String, TagDef>,
    /// Structure data types by name.
    pub data_types: IndexMap<Option<String>, Arc<DataType>>,
    /// The AOI probes applied to data type objects (Python's `data_type['aoi']`): a probe belongs to the very
    /// `Arc` it is paired with (compare with [`Arc::ptr_eq`]), not to every type of that name.
    pub probes: Vec<(Arc<DataType>, AoiProbe)>,
}

/// A tag's or a member's definition returned by [`LogixDriver::get_tag_info`].
#[derive(Clone, Debug, PartialEq)]
pub enum TagDefinition {
    /// A whole tag.
    Tag(TagDef),
    /// A structure member.
    Member(MemberInfo),
}

// ------------------------------------------------------------------------------------------------ requests

/// A connected service the driver built, taking its sequence count when it was built (as the Python packets
/// do), sent alone or embedded in a multi-service packet.  `key` names the request to its sender (the read and
/// write engine uses its own key type); a tag table version check has none.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Request<K> {
    /// The sequence count taken when the request was built.
    pub(crate) sequence: u16,
    /// The service message without its sequence count (what is embedded in a multi-service packet).
    pub(crate) message: Vec<u8>,
    /// A fragmented read or write: always sent alone.
    pub(crate) fragmented: bool,
    /// The sender's name for the request, None for a tag table version check.
    pub(crate) key: Option<K>,
}

impl<K> Request<K> {
    /// A request built now, taking the next sequence count.
    pub(crate) fn new(conn: &mut CipConnection, message: Vec<u8>, key: K) -> Self {
        Request {
            sequence: conn.next_sequence(),
            message,
            fragmented: false,
            key: Some(key),
        }
    }

    /// A tag table version check built now, taking the next sequence count.
    pub(crate) fn version_check(conn: &mut CipConnection) -> Self {
        Request {
            sequence: conn.next_sequence(),
            message: TAG_TABLE_VERSION_SERVICE.to_vec(),
            fragmented: false,
            key: None,
        }
    }

    /// True for a tag table version check.
    pub(crate) fn is_version_check(&self) -> bool {
        self.key.is_none()
    }

    /// The size Python counts for packing: the message with its 2-byte sequence count (embedded, the count
    /// becomes a 2-byte offset).
    fn packed_size(&self) -> usize {
        2 + self.message.len()
    }
}

/// A packet to send: one request alone, or several in a multi-service packet with its own sequence count.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Packet<K> {
    /// A request sent alone.
    Single(Request<K>),
    /// A multi-service packet.
    Multi {
        /// The packet's sequence count.
        sequence: u16,
        /// The embedded requests, in order.
        requests: Vec<Request<K>>,
    },
}

impl<K> Packet<K> {
    /// The CIP message of the packet (without its sequence count).
    pub(crate) fn message(&self) -> Result<Vec<u8>> {
        match self {
            Packet::Single(r) => Ok(r.message.clone()),
            Packet::Multi { requests, .. } => {
                let messages: Vec<&[u8]> = requests.iter().map(|r| r.message.as_slice()).collect();
                packets::multi_service_message(&messages)
            }
        }
    }

    /// The packet's sequence count.
    pub(crate) fn sequence(&self) -> u16 {
        match self {
            Packet::Single(r) => r.sequence,
            Packet::Multi { sequence, .. } => *sequence,
        }
    }
}

// ------------------------------------------------------------------------------------------------ state

/// A template's raw definition and where it came from (a tag cache file load, or 0 when read).
#[derive(Clone, Debug)]
pub(crate) struct CachedTemplate {
    pub(super) makeup: TemplateMakeup,
    pub(super) data: Arc<Vec<u8>>,
    pub(super) origin: u64,
}

/// The per-connection template caches of the Python driver's `_cache`.
#[derive(Clone, Debug, Default)]
pub(crate) struct TemplateCache {
    /// `id:struct`: structure makeups read since the last upload started.
    pub(crate) structs: HashMap<u16, TemplateMakeup>,
    /// `id:template`: raw templates, kept over online edits.
    pub(crate) templates: HashMap<u16, CachedTemplate>,
    /// `id:udt`: parsed data types of the current upload, in the order they were parsed.
    pub(crate) udts: IndexMap<u16, Arc<DataType>>,
    /// `id:aoi`: AOI probes and the makeup they were made at.
    pub(crate) aois: HashMap<u16, (TemplateMakeup, AoiProbe)>,
    /// `descriptions`: program references, member identifiers and Description indexes.
    pub(crate) descriptions: crate::logix::descriptions::DescriptionCache,
}

impl TemplateCache {
    pub(super) fn clear(&mut self) {
        self.structs.clear();
        self.templates.clear();
        self.udts.clear();
        self.aois.clear();
        self.descriptions = Default::default();
    }
}

/// The options kept from [`LogixOptions`] (Python's `_init_args` and friends).
#[derive(Clone, Debug)]
pub(crate) struct InitArgs {
    /// Upload on connect (`init_tags` and not `lazy_tags`).
    pub(crate) init_tags: bool,
    /// The startup upload includes the programs.
    pub(crate) init_program_tags: bool,
    /// Tag name prefix filter.
    pub(crate) tag_namespace_filter: String,
    /// Tag definitions are resolved at their first use.
    pub(crate) lazy_tags: bool,
    /// The tag cache file.
    pub(crate) tag_cache_file: Option<PathBuf>,
}

/// The state of a Logix driver: the connection and everything the Python `LogixDriver` keeps.
pub(crate) struct Logix {
    /// The CIP connection.
    pub(crate) conn: CipConnection,
    /// Options.
    pub(crate) args: InitArgs,
    /// Controller info.
    pub(crate) info: ControllerInfo,
    /// The target is a Micro800: no multi-service packets, no program name, no instance IDs.
    pub(crate) micro800: bool,
    /// Tags are requested by symbol instance ID (Python's `_cfg["use_instance_ids"]`).
    pub(crate) use_instance_ids: bool,
    /// The controller reports its tag table version.
    pub(crate) tag_table_detection: bool,
    /// The tag table version `tags` was loaded at, None if unknown.
    pub(crate) tag_table_version: Option<TagTableVersion>,
    /// Download and project timestamps of the kept templates.
    pub(super) templates_read_at: Option<(i32, i32, i32)>,
    /// Until when reloads are backed off, and the error refused requests get meanwhile.
    reload_backoff: Option<(Instant, String)>,
    /// Tag definitions by name, in upload order.
    pub(crate) tags: IndexMap<String, TagDef>,
    /// Incremented whenever `tags` is replaced (not when a lazy load adds to it): a memo of parsed requests
    /// is valid for one generation, as Python's memo is for one `_tags` dict.
    pub(crate) tags_generation: u64,
    /// Structure data types by name (None for a template without one).
    pub(crate) data_types: IndexMap<Option<String>, Arc<DataType>>,
    /// Lazy tags: each scope's symbol list, read once.
    pub(crate) lazy_tag_lists: HashMap<Option<String>, IndexMap<String, Symbol>>,
    /// Template caches.
    pub(crate) cache: TemplateCache,
    /// The AOI probes applied to data type objects (Python's `data_type['aoi']`).
    pub(crate) aoi_applied: AppliedProbes,
    /// Incremented whenever `tags`, `data_types` or `aoi_applied` change (see [`LogixDriver::definitions`]).
    pub(crate) definitions: Arc<AtomicU64>,
    clock_offset: Duration,
}

/// The result of a reply that may fail: Python's `TagError` from `response.error` of a generic message.
pub(super) fn generic_error(reply: &GenericReply) -> String {
    reply
        .tag
        .error
        .as_ref()
        .map_or_else(|| "None".into(), |e| e.message.clone())
}

/// Wraps a failure other than a CommError as a ResponseError with `message` (Python's `raise ... from err`).
pub(super) fn wrap(err: Error, message: &str) -> Error {
    match err {
        Error::Comm { .. } => err,
        _ => Error::response(message),
    }
}

impl Logix {
    /// A closed driver state for `path` (Logix path parsing: a bare IP means slot 0).
    pub(crate) fn new(path: &str, options: LogixOptions, connector: Connector) -> Result<Self> {
        let conn = CipConnection::new(path, options.cip, connector, true)?;
        Ok(Logix {
            conn,
            args: InitArgs {
                init_tags: options.init_tags && !options.lazy_tags,
                init_program_tags: options.init_program_tags,
                tag_namespace_filter: options.tag_namespace_filter,
                lazy_tags: options.lazy_tags,
                tag_cache_file: options.tag_cache_file,
            },
            info: ControllerInfo::default(),
            micro800: false,
            use_instance_ids: true,
            tag_table_detection: false,
            tag_table_version: None,
            templates_read_at: None,
            reload_backoff: None,
            tags: IndexMap::new(),
            tags_generation: 0,
            data_types: IndexMap::new(),
            lazy_tag_lists: HashMap::new(),
            cache: TemplateCache::default(),
            aoi_applied: AppliedProbes::default(),
            definitions: Arc::new(AtomicU64::new(0)),
            clock_offset: Duration::ZERO,
        })
    }

    /// Marks the tag definitions changed, for the bindings rendering them.
    pub(crate) fn definitions_changed(&self) {
        self.definitions.fetch_add(1, Ordering::Release);
    }

    /// The driver's clock: now, moved by `advance_clock` (a test clock moved past the range of `Instant` stays
    /// at now instead of panicking).
    fn now(&self) -> Instant {
        let now = Instant::now();
        now.checked_add(self.clock_offset).unwrap_or(now)
    }

    // -------------------------------------------------------------------------------------------- open/close

    /// Registers a session and initializes the driver; on an initialization failure the connection is closed
    /// (its CommError ignored) and the failure returned, so the next `open()` reconnects.
    pub(crate) fn open(&mut self) -> Result<bool> {
        if self.conn.connected() {
            return Ok(true);
        }
        let opened = self.conn.open()?;
        if opened {
            if self.args.lazy_tags {
                self.reset_lazy_tags();
            }
            if let Err(err) = self.initialize_driver(false) {
                if let Err(close) = self.conn.close() {
                    log::debug!("close after a failed initialization: {close}");
                }
                return Err(err);
            }
        }
        Ok(opened)
    }

    /// Identity, program name, tag table version and tag list. On a background `reconnect` the tag
    /// definitions are kept when the controller (serial) and its tag table version are unchanged.
    fn initialize_driver(&mut self, reconnect: bool) -> Result<()> {
        log::info!("Initializing driver...");
        let identity = self.conn.list_identity()?;
        log::debug!("Identified target: {identity:?}");
        self.micro800 = identity
            .as_ref()
            .is_some_and(|i| i.identity.product_name.starts_with(MICRO800_PREFIX));
        let serial = self.info.serial().map(str::to_owned);
        let plc = self.plc_info()?;
        let old = std::mem::replace(
            &mut self.info,
            ControllerInfo {
                identity: Some(plc.identity),
                keyswitch: Some(plc.keyswitch),
                ..ControllerInfo::default()
            },
        );
        let same_serial = self.info.serial() == serial.as_deref();
        if !same_serial {
            // template instance ids are the controller's
            self.cache.templates.clear();
            self.cache.aois.clear();
        }
        self.reload_backoff = None;

        self.use_instance_ids = self.revision_major() >= MIN_VER_INSTANCE_IDS && !self.micro800;
        if !self.micro800 {
            self.get_plc_name()?;
        }
        if self.micro800 && matches!(self.conn.cip_path().last(), Some(Segment::Port { .. })) {
            self.conn.cip_path_mut().pop(); // the backplane segment is not used by these controllers
        }

        // an ID can name another tag after an online edit, IDs are only used if the version shows edits
        self.tag_table_detection = false;
        let mut version = None;
        if self.use_instance_ids {
            version = self.read_tag_table_version()?;
            self.tag_table_detection = version.is_some();
            if self.tags.is_empty() {
                self.tag_table_version = version;
            }
            if !self.tag_table_detection {
                log::warn!(
                    "The controller does not report its tag table version, tag table change detection is \
                     unavailable: tags are requested by name instead of by instance ID"
                );
                self.use_instance_ids = false;
            }
        }
        let unchanged =
            reconnect && same_serial && version.is_some() && version == self.tag_table_version;
        if unchanged {
            // the programs, tasks and modules came with the kept tag list (program-scoped tags need them)
            self.info.programs = old.programs;
            self.info.tasks = old.tasks;
            self.info.modules = old.modules;
        }
        if reconnect && self.args.lazy_tags && !unchanged {
            self.reset_lazy_tags();
            self.tag_table_version = version;
        }
        if self.args.init_tags && !unchanged {
            let scope = self.startup_scope();
            let filter = self.args.tag_namespace_filter.clone();
            self.load_tag_list(scope.as_deref(), true, &filter, version)?;
        }
        log::info!("Initialization complete.");
        Ok(())
    }

    pub(super) fn startup_scope(&self) -> Option<String> {
        self.args.init_program_tags.then(|| "*".to_owned())
    }

    /// Forgets the tag definitions and every cache (lazy tags, on connect and after a tag table change).
    pub(crate) fn reset_lazy_tags(&mut self) {
        self.tags = IndexMap::new();
        self.tags_generation += 1;
        self.data_types = IndexMap::new();
        self.definitions_changed();
        self.lazy_tag_lists.clear();
        self.cache.clear();
        self.aoi_applied.clear();
    }

    // -------------------------------------------------------------------------------------------- info

    /// The major revision of the controller, 0 if unknown.
    pub(crate) fn revision_major(&self) -> u32 {
        self.info.revision_major().map_or(0, u32::from)
    }

    /// Reads the identity and keyswitch into `info` and returns them.
    fn plc_info(&mut self) -> Result<PlcInfo> {
        let msg = GenericMessage {
            service: service::GET_ATTRIBUTES_ALL,
            class_code: LogicalValue::Int(class::IDENTITY.into()),
            instance: LogicalValue::Raw(vec![0x01]),
            connected: false,
            unconnected_send: !self.micro800,
            name: "get_plc_info".into(),
            ..GenericMessage::default()
        };
        let read = |conn: &mut CipConnection| -> Result<ModuleIdentity> {
            let reply = conn.generic_message(&msg)?;
            if !reply.is_ok() {
                return Err(Error::response(format!(
                    "get_plc_info did not return valid data - {}",
                    generic_error(&reply)
                )));
            }
            ModuleIdentity::decode(&mut Reader::new(reply.data().unwrap_or_default()))
        };
        let identity = read(&mut self.conn).map_err(|e| wrap(e, "Failed to get PLC info"))?;
        let keyswitch = status::keyswitch(identity.status[0], identity.status[1]).to_owned();
        self.info.identity = Some(identity.clone());
        self.info.keyswitch = Some(keyswitch.clone());
        Ok(PlcInfo {
            identity,
            keyswitch,
        })
    }

    /// Reads the program name (KB 23341) into `info["name"]`.
    pub(crate) fn get_plc_name(&mut self) -> Result<String> {
        self.conn.ensure_forward_open("get_plc_name")?;
        let msg = GenericMessage {
            service: service::GET_ATTRIBUTES_ALL,
            class_code: LogicalValue::Int(class::PROGRAM_NAME.into()),
            instance: LogicalValue::Int(1),
            name: "get_plc_name".into(),
            ..GenericMessage::default()
        };
        let read = |conn: &mut CipConnection| -> Result<String> {
            let reply = conn.generic_message(&msg)?;
            if !reply.is_ok() {
                return Err(Error::response(format!(
                    "response did not return valid data - {}",
                    generic_error(&reply)
                )));
            }
            let data = reply.data().unwrap_or_default();
            if data.is_empty() {
                return Ok(String::new()); // Python keeps the empty reply data as the name
            }
            match Elementary::String.decode(&mut Reader::new(data))? {
                Value::String(s) => Ok(s),
                _ => Err(Error::data("program name is not a string")),
            }
        };
        let name = read(&mut self.conn).map_err(|e| wrap(e, "failed to get the plc name"))?;
        self.info.name = Some(name.clone());
        Ok(name)
    }

    // -------------------------------------------------------------------------------------------- versions

    /// Requests by instance ID are checked against the tag table version.
    pub(crate) fn version_checks(&self) -> bool {
        self.use_instance_ids && self.tag_table_detection
    }

    /// Reads the tag table version (1756-PM020 step 5), None if the controller did not return it.
    pub(crate) fn read_tag_table_version(&mut self) -> Result<Option<TagTableVersion>> {
        let request = Request::<()>::version_check(&mut self.conn);
        let raw = self
            .conn
            .send_connected(request.sequence, &request.message)?;
        let mut reply = Reply::parse(ReplyKind::SendUnitData, raw);
        let version = parse_tag_table_version(&mut reply);
        if version.is_none() {
            log::info!(
                "Tag table version not read - {}",
                reply.error().unwrap_or_else(|| "None".into())
            );
        }
        Ok(version)
    }

    /// True if a version read differs from `loaded_at` or failed (None).
    #[allow(dead_code)] // for the read/write engine (logix/rw.rs)
    pub(crate) fn tag_table_changed(
        versions: &[Option<TagTableVersion>],
        loaded_at: Option<TagTableVersion>,
    ) -> bool {
        versions.iter().any(|v| v.is_none() || *v != loaded_at)
    }

    /// Loads the tag definitions again as `open()` did after the tag table version changed; if that fails
    /// (e.g. a download in progress) reloads are backed off and false is returned. CommErrors pass through.
    pub(crate) fn refresh_tag_table(&mut self) -> Result<bool> {
        log::info!("Tag table changed on the controller, loading the tag definitions again");
        if self.backoff_error().is_some() {
            return Ok(false);
        }
        let result = if self.args.lazy_tags {
            match self.read_tag_table_version() {
                Ok(Some(version)) => {
                    self.reset_lazy_tags();
                    self.tag_table_version = Some(version);
                    Ok(())
                }
                Ok(None) => Err(Error::response("the tag table version was not read")),
                Err(err) => Err(err),
            }
        } else {
            let scope = self.startup_scope();
            let filter = self.args.tag_namespace_filter.clone();
            self.load_tag_list(scope.as_deref(), true, &filter, None)
                .map(|_| ())
        };
        match result {
            Ok(()) => Ok(true),
            Err(err @ Error::Comm { .. }) => Err(err),
            Err(err) => {
                self.back_off(&format!("reload failed - {err}"));
                Ok(false)
            }
        }
    }

    /// No reload is attempted for the next [`RELOAD_BACKOFF`]: reads and writes get an error instead.
    pub(crate) fn back_off(&mut self, reason: &str) {
        let secs = RELOAD_BACKOFF.as_secs_f64();
        log::warn!("Tag table not reloaded, {reason}, next attempt in {secs:?} s");
        let error = format!(
            "Tag table is being reloaded, controller busy ({reason}), next attempt in {secs:?} s"
        );
        let now = self.now();
        self.reload_backoff = Some((now.checked_add(RELOAD_BACKOFF).unwrap_or(now), error));
    }

    /// The error of the requests refused while reloads are backed off, None if they are not.
    pub(crate) fn backoff_error(&self) -> Option<String> {
        match &self.reload_backoff {
            Some((until, error)) if self.now() < *until => Some(error.clone()),
            _ => None,
        }
    }

    /// The error refused requests get: the backoff error, kind Refused.
    #[allow(dead_code)] // for the read/write engine (logix/rw.rs)
    pub(crate) fn refused_error(&self) -> TagError {
        let message = self
            .reload_backoff
            .as_ref()
            .map(|(_, e)| e.clone())
            .unwrap_or_default();
        TagError::new(message, ErrorKind::Refused)
    }

    /// Loads the definitions again if the controller's tag table changed since they were loaded.
    pub(crate) fn check_tag_table(&mut self) -> Result<bool> {
        self.conn.ensure_forward_open("check_tag_table")?;
        if !self.version_checks() || self.backoff_error().is_some() {
            return Ok(false);
        }
        let Some(version) = self.read_tag_table_version()? else {
            self.back_off("the tag table version was not read");
            return Ok(false);
        };
        if Some(version) == self.tag_table_version {
            return Ok(false);
        }
        self.refresh_tag_table()
    }

    // -------------------------------------------------------------------------------------------- packing

    /// Groups consecutive requests into multi-service packets, in call order, bounding both the request and the
    /// reply size by the connection size. Fragmented requests, requests too big for a multi-service packet,
    /// and groups of one are sent alone; a Micro800 gets every request alone.
    ///
    /// With `version_checks` (reads only) every multi-service packet starts with a tag table version check, so
    /// a group of one is a packet of two, and a request sent alone gets a standalone check before and after it.
    /// Packets and checks take their sequence counts here, in Python's order.
    pub(crate) fn pack_multi_requests<K>(
        &mut self,
        sized_requests: Vec<(Request<K>, usize)>,
        version_checks: bool,
    ) -> Vec<Packet<K>> {
        if self.micro800 {
            return sized_requests
                .into_iter()
                .map(|(r, _)| Packet::Single(r))
                .collect();
        }
        let connection_size = usize::from(self.conn.connection_size());
        let mut empty_request = MULTISERVICE_READ_OVERHEAD;
        let mut empty_response = MULTISERVICE_REPLY_OVERHEAD;
        if version_checks {
            empty_request += TAG_TABLE_VERSION_REQUEST_SIZE;
            empty_response += TAG_TABLE_VERSION_REPLY_SIZE;
        }
        let mut packets: Vec<Packet<K>> = Vec::new();
        let mut group: Vec<Request<K>> = Vec::new();
        let (mut request_size, mut response_size) = (empty_request, empty_response);

        let flush = |conn: &mut CipConnection,
                     packets: &mut Vec<Packet<K>>,
                     group: &mut Vec<Request<K>>| {
            if version_checks && !group.is_empty() {
                // the check is built before the packet, as Python evaluates its arguments
                let check = Request::version_check(conn);
                let sequence = conn.next_sequence();
                let mut requests = Vec::with_capacity(group.len() + 1);
                requests.push(check);
                requests.append(group);
                packets.push(Packet::Multi { sequence, requests });
            } else if group.len() == 1 {
                packets.extend(group.drain(..).map(Packet::Single));
            } else if !group.is_empty() {
                let sequence = conn.next_sequence();
                packets.push(Packet::Multi {
                    sequence,
                    requests: std::mem::take(group),
                });
            }
        };

        for (request, reply_size) in sized_requests {
            let message_size = request.packed_size();
            if request.fragmented
                || empty_request + message_size > connection_size
                || empty_response + reply_size > connection_size
            {
                flush(&mut self.conn, &mut packets, &mut group);
                let last_is_check =
                    matches!(packets.last(), Some(Packet::Single(r)) if r.is_version_check());
                if version_checks && !last_is_check {
                    packets.push(Packet::Single(Request::version_check(&mut self.conn)));
                }
                packets.push(Packet::Single(request));
                if version_checks {
                    packets.push(Packet::Single(Request::version_check(&mut self.conn)));
                }
                (request_size, response_size) = (empty_request, empty_response);
                continue;
            }
            if request_size + message_size > connection_size
                || response_size + reply_size > connection_size
            {
                flush(&mut self.conn, &mut packets, &mut group);
                (request_size, response_size) = (empty_request, empty_response);
            }
            group.push(request);
            request_size += message_size;
            response_size += reply_size;
        }
        flush(&mut self.conn, &mut packets, &mut group);
        packets
    }

    /// Sends a packet as built, returning the reply of a request sent alone, or the reply of a multi-service
    /// packet and its services' replies.
    pub(crate) fn send_packet<K>(&mut self, packet: &Packet<K>) -> Result<(Reply, Vec<Reply>)> {
        let raw = self
            .conn
            .send_connected(packet.sequence(), &packet.message()?)?;
        Ok(match packet {
            Packet::Single(_) => (Reply::parse(ReplyKind::SendUnitData, raw), Vec::new()),
            Packet::Multi { requests, .. } => {
                let multi = parse_multi_service_reply(raw, requests.len());
                (multi.reply, multi.replies)
            }
        })
    }

    /// Sends the requests in multi-service packets and returns (key, reply) of each request answered in one
    /// with a valid reply. The others (sent alone, or a packet that was not answered) are left to the caller.
    pub(crate) fn send_batched<K>(
        &mut self,
        sized_requests: Vec<(Request<K>, usize)>,
    ) -> Result<Vec<(K, Reply)>> {
        let mut answered = Vec::new();
        for packet in self.pack_multi_requests(sized_requests, false) {
            if let Packet::Multi { .. } = &packet {
                let (reply, replies) = self.send_packet(&packet)?;
                if replies.is_empty() {
                    log::info!(
                        "Multi-service request not answered, sending its requests alone - {}",
                        reply.error().unwrap_or_else(|| "None".into())
                    );
                }
                let Packet::Multi { requests, .. } = packet else {
                    continue;
                };
                for (request, reply) in requests.into_iter().zip(replies) {
                    if let (Some(key), true) = (request.key, reply.is_valid()) {
                        answered.push((key, reply));
                    }
                }
            }
        }
        Ok(answered)
    }

    // -------------------------------------------------------------------------------------------- tag info

    /// Resolves a tag's definition, the lazy tags way: read the scope's symbol list once and only the
    /// templates this tag needs. Returns the tag's name in `tags`.
    pub(crate) fn load_tag_definition(&mut self, name: &str) -> Result<String> {
        self.conn.ensure_forward_open("_load_tag_definition")?;
        let (program, symbol_name) = match name.strip_prefix("Program:") {
            Some(_) => match name.split_once('.') {
                Some((scope, symbol)) => (
                    Some(scope["Program:".len()..].to_owned()),
                    symbol.to_owned(),
                ),
                None => {
                    return Err(Error::data(
                        "not enough values to unpack (expected 2, got 1)",
                    ));
                }
            },
            None => (None, name.to_owned()),
        };
        if !self.lazy_tag_lists.contains_key(&program) {
            let raw = self.get_instance_attribute_list_service(program.as_deref(), 0)?;
            let mut by_name = IndexMap::with_capacity(raw.len());
            for symbol in raw {
                by_name.insert(symbol.tag_name.clone(), symbol);
            }
            self.lazy_tag_lists.insert(program.clone(), by_name);
        }
        // only the one symbol is copied: a scope's list can hold thousands
        let empty = IndexMap::new();
        let list = self.lazy_tag_lists.get(&program).unwrap_or(&empty);
        let symbol_name = tag_key(list, &symbol_name);
        let symbol = list
            .get(&symbol_name)
            .filter(|s| {
                !symbol_name.starts_with("__")
                    && s.symbol_type & 0x1000 == 0
                    && symbol_name.starts_with(self.args.tag_namespace_filter.as_str())
            })
            .cloned();
        let Some(symbol) = symbol else {
            return Err(Error::request_kind(
                format!("Tag doesn't exist - {name}"),
                ErrorKind::NotFound,
            ));
        };
        let name = match &program {
            Some(p) => format!("Program:{p}.{symbol_name}"),
            None => symbol_name,
        };
        let tag = self.create_tag(&name, &symbol)?;
        self.tags.insert(name.clone(), tag);
        self.definitions_changed();
        Ok(name)
    }

    /// The definition of `base` or of its member `attrs`; with lazy tags an unknown tag is resolved from the
    /// controller first. Errors are RequestErrors (NotFound for a missing name) or CommErrors.
    pub(crate) fn resolve_tag_info(&mut self, base: &str, attrs: &[String]) -> Result<TagInfo<'_>> {
        let name = tag_key(&self.tags, base);
        if !self.tags.contains_key(&name)
            && self.args.lazy_tags
            && let Err(err) = self.load_tag_definition(&name)
        {
            return Err(match err {
                Error::Request { .. } | Error::Comm { .. } => err,
                other => {
                    let attrs: Vec<String> = attrs.iter().map(|a| py_str_repr(a)).collect();
                    let kind = match other {
                        Error::Response { .. } => ErrorKind::Comm,
                        _ => ErrorKind::BadRequest,
                    };
                    log::error!("failed to get tag data for: {base}: {other}");
                    Error::request_kind(
                        format!("failed to get tag data for: {base}, [{}]", attrs.join(", ")),
                        kind,
                    )
                }
            });
        }
        tag_info(&self.tags, base, attrs)
    }

    // -------------------------------------------------------------------------------------------- renderings

    /// A tag's dict, its data types with their AOI probes.
    pub(crate) fn tag_py(&self, tag: &TagDef) -> PyObj {
        tag_py(tag, &self.aoi_applied)
    }

    /// A member's dict, its data types with their AOI probes.
    pub(crate) fn member_py(&self, member: &MemberInfo) -> PyObj {
        let mut obj = member.to_py();
        add_aoi_under(&mut obj, &member.data_type, &self.aoi_applied);
        obj
    }
}

/// A tag's dict, its data types with their AOI probes.
fn tag_py(tag: &TagDef, applied: &AppliedProbes) -> PyObj {
    let mut obj = tag.to_py();
    add_aoi_under(&mut obj, &tag.data_type, applied);
    obj
}

fn tags_py(tags: &IndexMap<String, TagDef>, applied: &AppliedProbes) -> PyObj {
    PyObj::Dict(
        tags.iter()
            .map(|(name, tag)| (PyObj::Str(name.clone()), tag_py(tag, applied)))
            .collect(),
    )
}

fn data_types_py(
    data_types: &IndexMap<Option<String>, Arc<DataType>>,
    applied: &AppliedProbes,
) -> PyObj {
    PyObj::Dict(
        data_types
            .iter()
            .map(|(name, dt)| {
                let mut obj = dt.to_py();
                add_aoi(&mut obj, dt, applied);
                (name.clone().map_or(PyObj::None, PyObj::Str), obj)
            })
            .collect(),
    )
}

// ------------------------------------------------------------------------------------------------ time

/// The PLC time in microseconds since 1970-01-01 UTC formatted as the Python driver's default
/// (`"%A, %B %d, %Y %I:%M:%S%p"`), in UTC.
pub fn format_plc_time_utc(microseconds: u64) -> String {
    const DAYS: [&str; 7] = [
        "Thursday",
        "Friday",
        "Saturday",
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
    ];
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let secs = microseconds / 1_000_000;
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let (hour, minute, second) = (rem / 3600, rem % 3600 / 60, rem % 60);
    // civil from days (Howard Hinnant), days since 1970-01-01
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let hour12 = match hour % 12 {
        0 => 12,
        h => h,
    };
    format!(
        "{}, {} {day:02}, {year} {hour12:02}:{minute:02}:{second:02}{}",
        DAYS[(days % 7) as usize],
        MONTHS[(month - 1) as usize],
        if hour < 12 { "AM" } else { "PM" }
    )
}

// ------------------------------------------------------------------------------------------------ driver

/// An EtherNet/IP driver for ControlLogix, CompactLogix and Micro800 controllers (the Python
/// `LogixDriver`): its tag definitions are uploaded on connect (or resolved lazily) and checked against the
/// controller's tag table version.
///
/// Thread-safe, on a [session](crate::session): one session thread does every request, in queue order.
/// Reads queued together from several threads (or with [`read_async`](Self::read_async) and subscriptions)
/// go out as one read; a caller alone sends exactly what it sent before sessions. A driver from
/// [`new`](Self::new) reconnects in the background after a lost link and sends a keep-alive when idle (see
/// [`SessionOptions`]); one from [`with_connector`](Self::with_connector) does neither.
///
/// [`connected`](Self::connected) and [`connection_state`](Self::connection_state) never wait. The accessors of
/// the driver's state ([`tags`](Self::tags), [`info_py`](Self::info_py), [`connection_size`](Self::connection_size),
/// ...) wait for the request in flight, a background reconnect included.
pub struct LogixDriver {
    pub(crate) session: Session<Logix>,
    definitions: Arc<AtomicU64>,
    link: Arc<LinkFlags>,
}

/// What [`LogixDriver`]'s accessors read without waiting for the request in flight: published by the session
/// after every request (and by the setters), so they never wait for I/O such as a reconnect or an upload.
pub(crate) struct LogixFacts {
    connection_size: u16,
    socket_timeout: Option<Duration>,
    info: ControllerInfo,
    micro800: bool,
    use_instance_ids: bool,
    tag_table_version: Option<TagTableVersion>,
    /// `definitions` at the time `tags`, `data_types` and `probes` were taken.
    definitions: u64,
    tags_generation: u64,
    tags: Arc<IndexMap<String, TagDef>>,
    data_types: Arc<IndexMap<Option<String>, Arc<DataType>>>,
    probes: Arc<AppliedProbes>,
}

impl Protocol for Logix {
    type Facts = LogixFacts;

    /// The tag definitions are copied only when they changed since `previous`.
    fn facts(&self, previous: Option<&LogixFacts>) -> LogixFacts {
        let definitions = self.definitions.load(Ordering::Acquire);
        let (tags, data_types, probes) = match previous {
            Some(p)
                if p.definitions == definitions && p.tags_generation == self.tags_generation =>
            {
                (
                    Arc::clone(&p.tags),
                    Arc::clone(&p.data_types),
                    Arc::clone(&p.probes),
                )
            }
            _ => (
                Arc::new(self.tags.clone()),
                Arc::new(self.data_types.clone()),
                Arc::new(self.aoi_applied.clone()),
            ),
        };
        LogixFacts {
            connection_size: self.conn.connection_size(),
            socket_timeout: self.conn.socket_timeout(),
            info: self.info.clone(),
            micro800: self.micro800,
            use_instance_ids: self.use_instance_ids,
            tag_table_version: self.tag_table_version,
            definitions,
            tags_generation: self.tags_generation,
            tags,
            data_types,
            probes,
        }
    }

    fn endpoint(&self) -> String {
        format!("{}:{}", self.conn.host(), self.conn.port())
    }

    fn open(&mut self) -> Result<bool> {
        Logix::open(self)
    }

    /// Reconnects keeping the tag definitions when the controller and its tag table version are unchanged.
    fn reopen(&mut self) -> Result<bool> {
        if self.conn.connected() {
            return Ok(true);
        }
        if !self.conn.open_with_cause()? {
            return Ok(false);
        }
        if let Err(err) = self.initialize_driver(true) {
            if let Err(close) = self.conn.close() {
                log::debug!("close after a failed initialization: {close}");
            }
            return Err(err);
        }
        Ok(true)
    }

    fn close(&mut self) -> Result<()> {
        self.conn.close()
    }

    fn drop_link(&mut self) {
        self.conn.drop_connection();
    }

    fn connected(&self) -> bool {
        self.conn.connected()
    }

    fn read(&mut self, tags: &[&str]) -> Result<Vec<TagResult>> {
        self.read_tags(tags)
    }

    fn write(&mut self, items: &[(&str, Value)]) -> Result<Vec<TagResult>> {
        self.write_tags(items)
    }

    fn keep_alive(&mut self) -> Result<()> {
        self.conn.keep_alive()
    }

    fn attach_traffic(&mut self, traffic: Arc<Traffic>) {
        self.conn.set_traffic(traffic);
    }
}

impl LogixDriver {
    /// A driver for `path` (`ip`, `ip/slot` or a CIP route) over TCP; not connected until [`open`](Self::open).
    /// It reconnects and keeps the link alive ([`SessionOptions::default`]).
    pub fn new(path: &str, options: LogixOptions) -> Result<Self> {
        Self::with_session(path, options, SessionOptions::default(), tcp_connector())
    }

    /// A driver opening its transports with `connector`, without reconnect or keep-alive
    /// ([`SessionOptions::off`]): the behaviour of a driver before sessions.
    pub fn with_connector(path: &str, options: LogixOptions, connector: Connector) -> Result<Self> {
        Self::with_session(path, options, SessionOptions::off(), connector)
    }

    /// A driver with explicit session options, opening its transports with `connector`.
    pub fn with_session(
        path: &str,
        options: LogixOptions,
        session: SessionOptions,
        connector: Connector,
    ) -> Result<Self> {
        let state = Logix::new(path, options, connector)?;
        Ok(LogixDriver {
            definitions: Arc::clone(&state.definitions),
            link: state.conn.link(),
            session: Session::new(state, session),
        })
    }

    /// Locks the state for an accessor that does no I/O. If a thread panicked holding the lock, the connection
    /// is dropped first (a reply may be left unread) and the driver stays usable.
    pub(crate) fn lock(&self) -> MutexGuard<'_, Logix> {
        self.session.lock()
    }

    /// Runs `f` with the state on the session thread, in queue order, and waits for it.
    pub(crate) fn run<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Logix) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        self.session.call(f).wait()
    }

    /// Opens the connection and initializes the driver (identity, program name, tag table version, tag list).
    /// Ok(false) if the session was refused; a failed initialization closes the connection and is returned.
    /// During a reconnect it tries at once; success ends the outage.
    pub fn open(&self) -> Result<bool> {
        self.session.open().wait()
    }

    /// Closes the CIP connection and the session. Requests still queued fail with `CommError("driver
    /// closed")`, subscriptions end and reconnecting stops; the request in flight finishes first. The driver
    /// can be opened again. Do not call it while holding a lock one of this driver's callbacks waits for.
    pub fn close(&self) -> Result<()> {
        self.session.close()
    }

    /// Stops the session and callback threads and fails pending requests without closing the connection (what
    /// drop does); reconnecting stops and subscriptions end. Every callback already queued runs before it
    /// returns (unless called from a callback). The next request starts the session thread again.
    pub fn stop(&self) {
        self.session.stop();
    }

    /// True while a session is registered. Never waits for a request or a reconnect.
    pub fn connected(&self) -> bool {
        if self.session.poisoned() {
            return self.lock().conn.connected(); // drops the link a panic may have left half-read
        }
        self.link.opened()
    }

    /// Where the link is: closed, connected, or reconnecting in the background. Never blocks on I/O.
    pub fn connection_state(&self) -> ConnectionState {
        self.session.state()
    }

    /// The connection diagnostics: request, reply, error and timeout counts, reconnects, round trips, the queue
    /// and the last error (see [`SessionStats`]). Never waits for I/O.
    pub fn stats(&self) -> SessionStats {
        self.session.stats()
    }

    /// Zeroes the counters of [`stats`](Self::stats) and forgets the last error and reconnect cause.
    pub fn reset_stats(&self) {
        self.session.reset_stats();
    }

    /// Sets (or with None removes) the callback told of connection changes (connected, disconnected,
    /// reconnecting), on the driver's callback thread. Once this returns, the old callback is not running
    /// and will not be called again, unless this is called from the callback thread.
    pub fn set_connection_callback(&self, callback: Option<ConnectionCallback>) {
        self.session.set_connection_callback(callback);
    }

    /// [`read`](Self::read) without waiting: the handle completes on the session thread. Reads queued
    /// together, from any thread, are sent as one read.
    pub fn read_async(&self, tags: &[&str]) -> Handle<Vec<TagResult>> {
        self.session.read(tags)
    }

    /// [`write`](Self::write) without waiting. Writes run in queue order and are never merged or sent again.
    pub fn write_async(&self, items: &[(&str, Value)]) -> Handle<Vec<TagResult>> {
        self.session.write(items)
    }

    /// Reads `tags` every `options.interval` (packed with the other reads) and delivers those that changed
    /// (see [`Subscription`]). Errors for no tags or a zero interval; no I/O here.
    pub fn subscribe(&self, tags: &[&str], options: SubscribeOptions) -> Result<Subscription> {
        self.session.subscribe(tags, options)
    }

    /// Maximum connected message size. Never waits for I/O.
    pub fn connection_size(&self) -> u16 {
        self.session.facts().connection_size
    }

    /// Sets the connection size used by the next Forward Open.
    pub fn set_connection_size(&self, size: u16) -> Result<()> {
        self.session
            .update(|state| state.conn.set_connection_size(size))
    }

    /// The socket timeout. Never waits for I/O.
    pub fn socket_timeout(&self) -> Option<Duration> {
        self.session.facts().socket_timeout
    }

    /// Sets the socket timeout.
    pub fn set_socket_timeout(&self, timeout: Option<Duration>) -> Result<()> {
        self.session
            .update(|state| state.conn.set_socket_timeout(timeout))
    }

    /// Sends a generic CIP message.
    pub fn generic_message(&self, msg: &GenericMessage) -> Result<GenericReply> {
        let msg = msg.clone();
        self.run(move |state| state.conn.generic_message(&msg))
    }

    /// Sends a connected CIP message (without sequence count) with the next sequence count and returns the
    /// raw reply frame. Does not open the CIP connection.
    pub fn send_connected_raw(&self, message: &[u8]) -> Result<Vec<u8>> {
        let message = message.to_vec();
        self.run(move |state| {
            let sequence = state.conn.next_sequence();
            state.conn.send_connected(sequence, &message)
        })
    }

    /// Sends an unconnected CIP message and returns the raw reply frame.
    pub fn send_unconnected_raw(&self, message: &[u8]) -> Result<Vec<u8>> {
        let message = message.to_vec();
        self.run(move |state| state.conn.send_unconnected(&message))
    }

    /// The identity of the module in `slot` of the rack at the end of the connection path.
    pub fn get_module_info(&self, slot: i64) -> Result<ModuleIdentity> {
        self.run(move |state| state.conn.get_module_info(slot))
    }

    /// The identity of the device at `route` (see [`crate::browse`]).
    pub fn identity_at(&self, route: &str) -> Result<ModuleIdentity> {
        let route = route.to_owned();
        self.run(move |state| state.conn.identity_at(&route))
    }

    /// What the ciplink device at `route` runs, None for any other device (see [`crate::browse::AppInfo`]).
    pub fn app_at(&self, route: &str) -> Result<Option<crate::browse::AppInfo>> {
        let route = route.to_owned();
        self.run(move |state| state.conn.app_at(&route))
    }

    /// The ports of the device at `route` (see [`crate::browse`]).
    pub fn ports_at(&self, route: &str) -> Result<Vec<crate::browse::PortInfo>> {
        let route = route.to_owned();
        self.run(move |state| state.conn.ports_at(&route))
    }

    /// The probes of `port`, built on the session thread; they run on connections of their own.
    fn scan(
        &self,
        route: &str,
        port: u16,
        nodes: Option<&[String]>,
    ) -> Result<crate::browse::Scan> {
        let route = route.to_owned();
        let nodes = nodes.map(<[String]>::to_vec);
        self.run(move |state| state.conn.scan(&route, port, nodes.as_deref()))
    }

    /// Probes the slots, nodes or IP addresses on `port` of the device at `route` (`nodes`, by default the
    /// port's own) from `workers` connections at once; the nodes in address order (see [`crate::browse`]).
    pub fn browse_port(
        &self,
        route: &str,
        port: u16,
        nodes: Option<&[String]>,
        workers: usize,
    ) -> Result<Vec<crate::browse::Node>> {
        Ok(self.scan(route, port, nodes)?.collect(workers))
    }

    /// [`browse_port`](Self::browse_port), calling `found` with each node as it answers (in any order) until it
    /// returns false.
    pub fn scan_port(
        &self,
        route: &str,
        port: u16,
        nodes: Option<&[String]>,
        workers: usize,
        found: &mut dyn FnMut(crate::browse::Node) -> bool,
    ) -> Result<()> {
        self.scan(route, port, nodes)?.run(workers, found);
        Ok(())
    }

    /// Identifies the target at `path` (Logix path parsing) with ListIdentity over a session of its own.
    pub fn list_identity(path: &str) -> Result<Option<ListIdentity>> {
        crate::cip::CipDriver::list_identity_with(
            path,
            CipOptions::default(),
            tcp_connector(),
            true,
        )
    }

    /// Discovers EtherNet/IP devices by broadcasting ListIdentity.
    pub fn discover(broadcast: &str) -> Vec<ListIdentity> {
        crate::cip::CipDriver::discover(broadcast)
    }

    /// Reads the controller's identity and keyswitch position and stores them in [`info`](Self::info_py).
    pub fn get_plc_info(&self) -> Result<PlcInfo> {
        self.run(Logix::plc_info)
    }

    /// Reads the name of the program running in the controller and stores it in the info.
    pub fn get_plc_name(&self) -> Result<String> {
        self.run(Logix::get_plc_name)
    }

    /// The program name read on connect, None before. Never waits for I/O.
    pub fn name(&self) -> Option<String> {
        self.session.facts().info.name.clone()
    }

    /// The controller's major revision, 0 if not known. Never waits for I/O.
    pub fn revision_major(&self) -> u32 {
        self.session
            .facts()
            .info
            .revision_major()
            .map_or(0, u32::from)
    }

    /// True if the target is a Micro800. Never waits for I/O.
    pub fn micro800(&self) -> bool {
        self.session.facts().micro800
    }

    /// True if tags are requested by symbol instance ID. Never waits for I/O.
    pub fn use_instance_ids(&self) -> bool {
        self.session.facts().use_instance_ids
    }

    /// Turns requests by instance ID on or off (Python's `_cfg["use_instance_ids"]`, for tests and tools).
    #[doc(hidden)]
    pub fn set_use_instance_ids(&self, on: bool) {
        self.session.update(|state| state.use_instance_ids = on);
    }

    /// The tag table version the tag definitions were loaded at, None if unknown. Never waits for I/O.
    pub fn tag_table_version(&self) -> Option<TagTableVersion> {
        self.session.facts().tag_table_version
    }

    /// Reads the PLC clock: the value is `{"microseconds": us since 1970 UTC}` (see
    /// [`format_plc_time_utc`]); a failed reply is the result's error.
    pub fn get_plc_time(&self) -> Result<TagResult> {
        let reply = self.run(|state| {
            state.conn.generic_message(&GenericMessage {
                service: service::GET_ATTRIBUTE_LIST,
                class_code: LogicalValue::Int(class::WALL_CLOCK.into()),
                instance: LogicalValue::Raw(vec![0x01]),
                request_data: vec![0x01, 0x00, 0x06, 0x00],
                ..GenericMessage::default()
            })
        })?;
        let mut error = reply.tag.error.clone();
        let mut value = None;
        if error.is_none() {
            match reply.data().and_then(|d| d.get(6..14)) {
                Some(us) => {
                    let mut bytes = [0u8; 8];
                    bytes.copy_from_slice(us);
                    let mut map = IndexMap::new();
                    map.insert(
                        "microseconds".into(),
                        Value::ULInt(u64::from_le_bytes(bytes)),
                    );
                    value = Some(Value::Struct(map));
                }
                None => {
                    // Python's Struct(n_bytes(6), ULINT) decode failure; with no data at all Python raises a
                    // TypeError (indexing b''), reported here as the 0- and 6-byte case: an empty message
                    let data = reply.data().unwrap_or_default();
                    let reason = match data.len() {
                        0 | 6 => String::new(), // BufferEmptyError
                        _ => format!("Error unpacking {} as Struct", py_bytes_repr(data)),
                    };
                    error = Some(TagError::new(
                        format!("Failed to parse reply - {reason}"),
                        ErrorKind::Other,
                    ));
                }
            }
        }
        Ok(TagResult {
            tag: "get_plc_time".into(),
            value,
            data_type: None,
            error,
        })
    }

    /// Sets the PLC clock to `microseconds` since 1970 UTC, or to this computer's clock if None.
    pub fn set_plc_time(&self, microseconds: Option<u64>) -> Result<TagResult> {
        let us = microseconds.unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_micros() as u64)
        });
        let mut data = Vec::with_capacity(12);
        data.extend(1u16.to_le_bytes()); // one attribute
        data.extend(6u16.to_le_bytes()); // attribute 6, the time
        data.extend(us.to_le_bytes());
        let reply = self.run(move |state| {
            state.conn.generic_message(&GenericMessage {
                service: service::SET_ATTRIBUTE_LIST,
                class_code: LogicalValue::Int(class::WALL_CLOCK.into()),
                instance: LogicalValue::Raw(vec![0x01]),
                request_data: data,
                name: "set_plc_time".into(),
                ..GenericMessage::default()
            })
        })?;
        Ok(reply.tag)
    }

    /// Uploads the tag list of `program`: None for the controller's tags, `"*"` for all, else a program name.
    /// With `cache` the result replaces [`tags`](Self::tags); `tag_namespace_filter` keeps only the tags whose
    /// name (without `Program:X.`) starts with it.
    pub fn get_tag_list(
        &self,
        program: Option<&str>,
        cache: bool,
        tag_namespace_filter: &str,
    ) -> Result<Vec<TagDef>> {
        let program = program.map(str::to_owned);
        let filter = tag_namespace_filter.to_owned();
        self.run(move |state| {
            state.conn.ensure_forward_open("get_tag_list")?;
            state.load_tag_list(program.as_deref(), cache, &filter, None)
        })
    }

    /// Loads the tag definitions again if the controller's tag table changed since they were loaded; true if
    /// they were. Without instance IDs, or while reloads are backed off, nothing is read and false returned.
    pub fn check_tag_table(&self) -> Result<bool> {
        self.run(Logix::check_tag_table)
    }

    /// The definition of a tag or member, e.g. `"MyUdt.Member"`; with lazy tags an unknown tag is resolved
    /// from the controller.
    pub fn get_tag_info(&self, tag_name: &str) -> Result<TagDefinition> {
        let (_, base, attrs) = split_tag_name(tag_name)?;
        self.run(move |state| {
            Ok(match state.resolve_tag_info(&base, &attrs)? {
                TagInfo::Tag(t) => TagDefinition::Tag(t.clone()),
                TagInfo::Member(m) => TagDefinition::Member(m.clone()),
            })
        })
    }

    /// [`get_tag_info`](Self::get_tag_info) as the Python driver's dict.
    pub fn get_tag_info_py(&self, tag_name: &str) -> Result<PyObj> {
        let (_, base, attrs) = split_tag_name(tag_name)?;
        self.run(move |state| {
            let info = match state.resolve_tag_info(&base, &attrs)? {
                TagInfo::Tag(t) => TagDefinition::Tag(t.clone()),
                TagInfo::Member(m) => TagDefinition::Member(m.clone()),
            };
            Ok(match &info {
                TagDefinition::Tag(t) => state.tag_py(t),
                TagDefinition::Member(m) => state.member_py(m),
            })
        })
    }

    /// The tag definitions by name, as of the latest request. Never waits for I/O.
    pub fn tags(&self) -> IndexMap<String, TagDef> {
        IndexMap::clone(&self.session.facts().tags)
    }

    /// Replaces the tag definitions, e.g. with another connection's to the same controller (their version is
    /// unknown, so the next checked read or write loads them again).
    pub fn set_tags(&self, tags: IndexMap<String, TagDef>) {
        self.session.update(|state| {
            state.tags = tags;
            state.tags_generation += 1;
            state.definitions_changed();
        });
    }

    /// Shares the tag definitions of another connection to the same controller (Python's
    /// `plc2._tags = plc1.tags`), with the AOI probes of their data types, which Python keeps on the shared
    /// data type dicts. Their version is this connection's, as in Python: unknown if this one has not
    /// connected yet, so the next check or checked read loads them again.
    pub fn share_tags_from(&self, other: &LogixDriver) {
        if std::ptr::eq(self, other) {
            return;
        }
        let (tags, probes) = {
            // as of the other's latest request, without waiting for its request in flight
            let from = other.session.facts();
            let mut probes = AppliedProbes::default();
            let mut seen = BTreeSet::new();
            for tag in from.tags.values() {
                from.probes
                    .copy_reachable(&tag.data_type, &mut probes, &mut seen);
            }
            (IndexMap::clone(&from.tags), probes)
        };
        self.session.update(|state| {
            state.tags = tags;
            state.tags_generation += 1;
            state.aoi_applied.0.extend(probes.0);
            state.prune_probes();
            state.definitions_changed();
        });
    }

    /// A number that changes whenever the tag definitions, the data types or their AOI probes change (an
    /// upload, a lazy load, shared tags), read without taking the driver's lock: a binding keeps what it built
    /// from [`definitions`](Self::definitions) while this is unchanged.
    pub fn definitions_version(&self) -> u64 {
        self.definitions.load(Ordering::Acquire)
    }

    /// The tag definitions, data types and AOI probes as they are now, with their
    /// [`definitions_version`](Self::definitions_version).
    pub fn definitions(&self) -> Definitions {
        self.definitions_since(u64::MAX, 0)
    }

    /// [`definitions`](Self::definitions) with only the tags after the first `count`, when the tag definitions
    /// are still those of `tags_generation` (lazy loads only add tags at the end); else all of them. As of the
    /// latest request: never waits for I/O.
    pub fn definitions_since(&self, tags_generation: u64, count: usize) -> Definitions {
        let facts = self.session.facts();
        let from = if facts.tags_generation == tags_generation && count <= facts.tags.len() {
            count
        } else {
            0
        };
        let tags = facts
            .tags
            .get_range(from..)
            .map_or_else(IndexMap::new, |new| {
                new.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
            });
        Definitions {
            version: facts.definitions,
            tags_generation: facts.tags_generation,
            tags_from: from,
            tags,
            data_types: IndexMap::clone(&facts.data_types),
            probes: facts.probes.entries(),
        }
    }

    /// The structure data types by name, as of the latest request. Never waits for I/O.
    pub fn data_types(&self) -> IndexMap<Option<String>, Arc<DataType>> {
        IndexMap::clone(&self.session.facts().data_types)
    }

    /// The AOI probe of a data type, None if it is not an AOI or was not probed. As of the latest request:
    /// never waits for I/O.
    pub fn aoi_probe(&self, data_type_name: &str) -> Option<AoiProbe> {
        let facts = self.session.facts();
        let data_type = facts.data_types.get(&Some(data_type_name.to_owned()))?;
        facts.probes.get(data_type).cloned()
    }

    /// `tags` (and `tags_json`) as the Python driver's dict, without type classes, AOI probes included. As of
    /// the latest request: never waits for I/O.
    pub fn tags_py(&self) -> PyObj {
        let facts = self.session.facts();
        tags_py(&facts.tags, &facts.probes)
    }

    /// `data_types` as the Python driver's dict, without type classes, AOI probes included. As of the latest
    /// request: never waits for I/O.
    pub fn data_types_py(&self) -> PyObj {
        let facts = self.session.facts();
        data_types_py(&facts.data_types, &facts.probes)
    }

    /// A tag list (from [`get_tag_list`](Self::get_tag_list)) as the Python driver's list of dicts, with the AOI
    /// probes as of the latest request. Never waits for I/O.
    pub fn tag_list_py(&self, tags: &[TagDef]) -> PyObj {
        let facts = self.session.facts();
        PyObj::List(tags.iter().map(|tag| tag_py(tag, &facts.probes)).collect())
    }

    /// What the driver knows about the controller (the Python driver's `info`). Never waits for I/O.
    pub fn info(&self) -> ControllerInfo {
        self.session.facts().info.clone()
    }

    /// Moves the driver's clock (the reload backoff) forward, for tests.
    #[doc(hidden)]
    pub fn advance_clock(&self, by: Duration) {
        let mut state = self.lock();
        state.clock_offset = state.clock_offset.saturating_add(by);
    }
}

impl fmt::Display for LogixDriver {
    /// Never waits for I/O.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let facts = self.session.facts();
        let info = &facts.info;
        let id = info.identity.as_ref();
        let revision = |part: fn(&ModuleIdentity) -> u8| id.map_or(-1, |i| i32::from(part(i)));
        write!(
            f,
            "Program Name: {}, Device: {}, Revision: {}.{}",
            info.name.as_deref().unwrap_or("None"),
            id.map_or("None", |i| i.product_name.as_str()),
            revision(|i| i.revision.major),
            revision(|i| i.revision.minor)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CommKind;

    fn conn() -> CipConnection {
        let connector: Connector =
            Box::new(|_, _, _| Err(Error::comm(CommKind::Connect, "no network in unit tests")));
        CipConnection::new("127.0.0.1", CipOptions::default(), connector, true).expect("path")
    }

    fn logix(size: u16) -> Logix {
        let connector: Connector =
            Box::new(|_, _, _| Err(Error::comm(CommKind::Connect, "no network in unit tests")));
        let options = LogixOptions {
            cip: CipOptions {
                connection_size: size,
                ..CipOptions::default()
            },
            ..LogixOptions::default()
        };
        Logix::new("127.0.0.1", options, connector).expect("new")
    }

    fn request(l: &mut Logix, len: usize, key: u32) -> Request<u32> {
        Request::new(&mut l.conn, vec![0x4C; len], key)
    }

    fn shape(packets: &[Packet<u32>]) -> Vec<String> {
        packets
            .iter()
            .map(|p| match p {
                Packet::Single(r) => match r.key {
                    Some(k) => format!("{k}@{}", r.sequence),
                    None => format!("check@{}", r.sequence),
                },
                Packet::Multi { sequence, requests } => {
                    let inner: Vec<String> = requests
                        .iter()
                        .map(|r| r.key.map_or("check".into(), |k| k.to_string()))
                        .collect();
                    format!("multi@{sequence}[{}]", inner.join(","))
                }
            })
            .collect()
    }

    fn data_type(name: &str) -> Arc<DataType> {
        Arc::new(DataType {
            name: Some(name.to_owned()),
            internal_tags: IndexMap::new(),
            attributes: Vec::new(),
            template: TemplateMakeup {
                object_definition_size: 0,
                structure_size: 0,
                member_count: 0,
                structure_handle: 0,
            },
            string: None,
            members: Vec::new(),
            bit_members: IndexMap::new(),
            private_members: indexmap::IndexSet::new(),
        })
    }

    #[test]
    fn probes_of_data_types_parsed_again_are_pruned_though_a_snapshot_holds_them() {
        let mut l = logix(500);
        let old = data_type("Valve");
        l.data_types.insert(Some("Valve".into()), Arc::clone(&old));
        l.aoi_applied.set(&old, AoiProbe::default());
        let snapshot = l.facts(None);
        // the next upload parses the type again: a new object, and only the snapshot keeps the old one
        let new = data_type("Valve");
        l.data_types.insert(Some("Valve".into()), Arc::clone(&new));
        l.aoi_applied.set(&new, AoiProbe::default());
        drop(old);
        l.prune_probes();
        assert_eq!(l.aoi_applied.0.len(), 1);
        assert!(l.aoi_applied.get(&new).is_some());
        assert_eq!(
            snapshot.probes.0.len(),
            1,
            "the snapshot keeps its own copy"
        );
    }

    #[test]
    fn packing_groups_requests_up_to_the_connection_size() {
        let mut l = logix(100);
        let sized: Vec<_> = (0..5).map(|k| (request(&mut l, 20, k), 10)).collect();
        // 10 + 3 x 22 = 76 fits, a fourth (98) too, the fifth would be 120
        let packets = l.pack_multi_requests(sized, false);
        assert_eq!(shape(&packets), ["multi@6[0,1,2,3]", "4@5"]);
    }

    #[test]
    fn packing_with_checks_starts_each_packet_with_one_and_surrounds_requests_sent_alone() {
        let mut l = logix(200);
        let mut sized = vec![(request(&mut l, 10, 0), 10)];
        let mut big = request(&mut l, 10, 1);
        big.fragmented = true;
        sized.push((big, 10));
        sized.push((request(&mut l, 10, 2), 10));
        let packets = l.pack_multi_requests(sized, true);
        // the check of a packet takes its count before the packet's own
        assert_eq!(
            shape(&packets),
            [
                "multi@5[check,0]",
                "check@6",
                "1@2",
                "check@7",
                "multi@9[check,2]"
            ]
        );
    }

    #[test]
    fn micro800_gets_every_request_alone() {
        let mut l = logix(4000);
        l.micro800 = true;
        let sized: Vec<_> = (0..3).map(|k| (request(&mut l, 4, k), 4)).collect();
        assert_eq!(
            shape(&l.pack_multi_requests(sized, true)),
            ["0@1", "1@2", "2@3"]
        );
    }

    #[test]
    fn version_check_takes_a_sequence_count() {
        let mut c = conn();
        let r = Request::<u8>::version_check(&mut c);
        assert_eq!((r.sequence, r.is_version_check()), (1, true));
        assert_eq!(c.next_sequence(), 2);
    }

    #[test]
    fn plc_time_formats_like_strftime_in_utc() {
        assert_eq!(
            format_plc_time_utc(0),
            "Thursday, January 01, 1970 12:00:00AM"
        );
        // 2024-02-29 13:05:09 UTC
        assert_eq!(
            format_plc_time_utc(1_709_211_909_000_000),
            "Thursday, February 29, 2024 01:05:09PM"
        );
    }

    #[test]
    fn backoff_survives_a_clock_moved_past_its_range() {
        let mut l = logix(4000);
        l.clock_offset = Duration::MAX;
        l.back_off("busy");
        assert!(l.backoff_error().is_some_and(|e| e.contains("busy")));
        assert!(!format_plc_time_utc(u64::MAX).is_empty());
    }
}
