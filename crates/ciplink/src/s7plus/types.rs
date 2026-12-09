//! Public data of the S7comm-plus driver: tags, structure types, symbols and CPU information.

use indexmap::IndexMap;

/// What a tag or member is. JSON: `"elementary"`, `"string"`, `"struct"`, `"data_block"` or `"area"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum S7Kind {
    /// An elementary value or an array of them.
    Elementary,
    /// STRING or WSTRING (or an array of them).
    String,
    /// A structure, UDT, FB instance or system type (or an array of them).
    Struct,
    /// A data block (top-level tag).
    DataBlock,
    /// An I, Q or M area (never returned as a tag; its PLC tags are).
    Area,
}

/// A top-level tag (a data block or a PLC tag of the I, Q or M area) or a structure member. JSON: an object of
/// these fields, `type_name` named `type`.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[non_exhaustive]
pub struct S7Tag {
    /// The name.
    pub name: String,
    /// S7 type name: `"REAL"`, `"STRING"`, `"DTL"`, `"IEC_TIMER"`, or a structure type's name (see
    /// [`S7Type::name`]).
    #[serde(rename = "type")]
    pub type_name: String,
    /// What it is.
    pub kind: S7Kind,
    /// The PLC type number (spec 13.5); 0 for a data block.
    pub softdatatype: u8,
    /// Element counts in declared order; empty for a scalar.
    pub dims: Vec<u32>,
    /// Declared lower bounds, same length as `dims`.
    pub lower_bounds: Vec<i32>,
    /// Maximum length of a STRING / WSTRING.
    pub string_length: Option<u16>,
    /// A member's LID; a data block's number for a data block.
    pub lid: u32,
    /// Member CRC from the type information (0 for a data block).
    pub member_crc: u32,
    /// Visible in HMI engineering.
    pub hmi_visible: bool,
    /// Accessible from HMI / OPC UA / web server.
    pub hmi_accessible: bool,
    /// Read-only for HMI.
    pub hmi_read_only: bool,
    /// The block comment of a data block (spec 13.2, attribute 4288); None for every other tag and member, and for
    /// a data block without a comment.
    pub description: Option<String>,
}

/// A structure type from the type information (spec 13.4).
/// JSON: an object of these fields.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[non_exhaustive]
pub struct S7Type {
    /// The type-info name when the PLC gives one, else the PLC data type's name from the block list when it
    /// matches the type unambiguously, else `"DTL"`, `"IEC_TIMER"` ... for known system types, else for a data
    /// block's own type the block's name and for an inline STRUCT `Owner_Member_Struct` (`"MyUdt_Inner_Struct"`),
    /// else the type RID as `"0x91000005"`.
    pub name: String,
    /// The type RID.
    pub rid: u32,
    /// Interface timestamp (attribute 529); packed struct values carry it.
    pub interface_timestamp: u64,
    /// The members in declaration order.
    pub members: IndexMap<String, S7Tag>,
}

/// A resolved symbol, as [`tag_list`](super::S7PlusDriver::tag_list) and
/// [`get_tag_info`](super::S7PlusDriver::get_tag_info) return it. JSON: an object of these fields, `type_name`
/// named `type`.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[non_exhaustive]
pub struct S7Symbol {
    /// The full name (`Line1.Conveyor.Speed`, `Line1.Items[3]`).
    pub name: String,
    /// S7 type name of the value.
    #[serde(rename = "type")]
    pub type_name: String,
    /// Element counts of a whole array; empty otherwise.
    pub dims: Vec<u32>,
    /// Area and LIDs in hex, as in the spec: `"8A0E0005.A.B"`.
    pub access: String,
    /// The address CRC sent with reads and writes; 0 when the path has an index.
    pub crc: u32,
    /// Visible in HMI engineering (AND of the path).
    pub hmi_visible: bool,
    /// Accessible from HMI (AND of the path).
    pub hmi_accessible: bool,
    /// Read-only for HMI (OR of the path).
    pub hmi_read_only: bool,
}

/// CPU information (spec 13.7). JSON: an object of these fields.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
#[non_exhaustive]
pub struct CpuInfo {
    /// PLC (station) name.
    pub name: Option<String>,
    /// Order number (MLFB).
    pub order_number: Option<String>,
    /// Serial number.
    pub serial_number: Option<String>,
    /// Hardware version.
    pub hardware_version: Option<u8>,
    /// Firmware version, `"V3.1.3"`.
    pub firmware: Option<String>,
    /// TIA Portal version of the project, `"19.0.0.0"`.
    pub engineering_version: Option<String>,
    /// Project name.
    pub project: Option<String>,
    /// Effective protection level (0: full access).
    pub protection_level: Option<u32>,
    /// Most items per read request.
    pub max_read: usize,
    /// Most items per write request.
    pub max_write: usize,
}

/// TIA softdatatype codes (spec 11.5, 13.5): the PLC-side type of a member in the type information.
pub(crate) mod sdt {
    /// No softdatatype (a data block).
    pub const NONE: u8 = 0;
    pub const BOOL: u8 = 1;
    pub const BYTE: u8 = 2;
    pub const CHAR: u8 = 3;
    pub const WORD: u8 = 4;
    pub const INT: u8 = 5;
    pub const DWORD: u8 = 6;
    pub const DINT: u8 = 7;
    pub const REAL: u8 = 8;
    pub const DATE: u8 = 9;
    pub const TIME_OF_DAY: u8 = 10;
    pub const TIME: u8 = 11;
    pub const S5TIME: u8 = 12;
    pub const DATE_AND_TIME: u8 = 14;
    /// A plain STRUCT, UDT or system struct member.
    pub const STRUCT: u8 = 17;
    pub const STRING: u8 = 19;
    /// An FB instance (its CRC type code, spec 11.7).
    pub const FB_INSTANCE: u8 = 21;
    pub const IEC_TIMER: u8 = 31;
    /// A BOOL in an optimized block.
    pub const BBOOL: u8 = 40;
    pub const LREAL: u8 = 48;
    pub const ULINT: u8 = 49;
    pub const LINT: u8 = 50;
    pub const LWORD: u8 = 51;
    pub const USINT: u8 = 52;
    pub const UINT: u8 = 53;
    pub const UDINT: u8 = 54;
    pub const SINT: u8 = 55;
    pub const WCHAR: u8 = 61;
    pub const WSTRING: u8 = 62;
    pub const LTIME: u8 = 64;
    pub const LTOD: u8 = 65;
    pub const LDT: u8 = 66;
    pub const DTL: u8 = 67;
    /// ANY and the other pointer types.
    pub const ANY: u8 = 96;
    pub const HW_ANY: u8 = 144;
    /// First and last of the other hardware identifiers (HW_IO, HW_SUBMODULE, ...).
    pub const HW_ID_FIRST: u8 = 145;
    pub const HW_ID_LAST: u8 = 156;
    pub const DB_ANY: u8 = 208;
}

/// The S7 name of a softdatatype (spec 11.5); `"SDT_<n>"` for one the driver does not know.
pub fn softdatatype_name(code: u8) -> String {
    let name = match code {
        sdt::BOOL | sdt::BBOOL => "BOOL",
        sdt::BYTE => "BYTE",
        sdt::CHAR => "CHAR",
        sdt::WORD => "WORD",
        sdt::INT => "INT",
        sdt::DWORD => "DWORD",
        sdt::DINT => "DINT",
        sdt::REAL => "REAL",
        sdt::DATE => "DATE",
        sdt::TIME_OF_DAY => "TIME_OF_DAY",
        sdt::TIME => "TIME",
        sdt::S5TIME => "S5TIME",
        sdt::DATE_AND_TIME => "DATE_AND_TIME",
        sdt::STRUCT => "STRUCT",
        sdt::STRING => "STRING",
        sdt::IEC_TIMER => "IEC_TIMER",
        sdt::LREAL => "LREAL",
        sdt::ULINT => "ULINT",
        sdt::LINT => "LINT",
        sdt::LWORD => "LWORD",
        sdt::USINT => "USINT",
        sdt::UINT => "UINT",
        sdt::UDINT => "UDINT",
        sdt::SINT => "SINT",
        sdt::WCHAR => "WCHAR",
        sdt::WSTRING => "WSTRING",
        sdt::LTIME => "LTIME",
        sdt::LTOD => "LTOD",
        sdt::LDT => "LDT",
        sdt::DTL => "DTL",
        sdt::ANY => "ANY",
        sdt::HW_ANY => "HW_ANY",
        sdt::HW_ID_FIRST..=sdt::HW_ID_LAST => "HW_ID",
        sdt::DB_ANY => "DB_ANY",
        _ => return format!("SDT_{code}"),
    };
    name.to_string()
}

/// The name of a known system type RID.
pub(crate) fn system_type_name(rid: u32) -> Option<&'static str> {
    match rid {
        0x0200_0043 => Some("DTL"),
        0x0200_001F => Some("IEC_TIMER"),
        _ => None,
    }
}
