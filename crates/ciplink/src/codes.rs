//! EtherNet/IP and CIP codes, defined once for the drivers, the adapter, the simulator and the bindings:
//! encapsulation commands and statuses, common packet format items, services, object classes, general and
//! extended statuses, and the PCCC statuses the drivers look at.
//!
//! Each has the width it has on the wire. Codes only one object or one module uses (the trend object's services,
//! the metadata object's) stay with it.

/// The data type field of a structure in Logix Read Tag replies and Write Tag requests (0x02A0, then the structure
/// handle), as its bytes on the wire.
pub const STRUCTURE_TYPE: [u8; 2] = [0xA0, 0x02];

/// Encapsulation commands (16-bit, little-endian on the wire).
pub mod command {
    /// NOP.
    pub const NOP: u16 = 0x0000;
    /// ListServices.
    pub const LIST_SERVICES: u16 = 0x0004;
    /// ListIdentity.
    pub const LIST_IDENTITY: u16 = 0x0063;
    /// ListInterfaces.
    pub const LIST_INTERFACES: u16 = 0x0064;
    /// RegisterSession.
    pub const REGISTER_SESSION: u16 = 0x0065;
    /// UnRegisterSession.
    pub const UNREGISTER_SESSION: u16 = 0x0066;
    /// SendRRData (unconnected messages).
    pub const SEND_RR_DATA: u16 = 0x006F;
    /// SendUnitData (connected messages).
    pub const SEND_UNIT_DATA: u16 = 0x0070;
}

/// Encapsulation statuses (32-bit).
pub mod encap_status {
    /// Invalid or unsupported encapsulation command.
    pub const INVALID_COMMAND: u32 = 0x01;
    /// Poorly formed or incorrect data.
    pub const BAD_DATA: u32 = 0x03;
    /// Invalid session handle.
    pub const INVALID_SESSION: u32 = 0x64;
    /// Message of invalid length.
    pub const INVALID_LENGTH: u32 = 0x65;
    /// Unsupported protocol version.
    pub const UNSUPPORTED_VERSION: u32 = 0x69;
}

/// Common packet format item types (16-bit).
pub mod item {
    /// Null address (unconnected messages).
    pub const NULL_ADDRESS: u16 = 0x0000;
    /// ListIdentity reply.
    pub const LIST_IDENTITY: u16 = 0x000C;
    /// ListServices reply.
    pub const LIST_SERVICES: u16 = 0x0100;
    /// Connected address (the connection id).
    pub const CONNECTED_ADDRESS: u16 = 0x00A1;
    /// Connected data.
    pub const CONNECTED_DATA: u16 = 0x00B1;
    /// Unconnected data.
    pub const UNCONNECTED_DATA: u16 = 0x00B2;
    /// Socket address, target to originator.
    pub const SOCKADDR_T_O: u16 = 0x8001;
    /// Sequenced address (class 1 I/O).
    pub const SEQUENCED_ADDRESS: u16 = 0x8002;
}

/// Service codes (8-bit; a reply has the high bit set).
pub mod service {
    /// Get Attributes All.
    pub const GET_ATTRIBUTES_ALL: u8 = 0x01;
    /// Get Attribute List.
    pub const GET_ATTRIBUTE_LIST: u8 = 0x03;
    /// Set Attribute List.
    pub const SET_ATTRIBUTE_LIST: u8 = 0x04;
    /// Start.
    pub const START: u8 = 0x06;
    /// Stop.
    pub const STOP: u8 = 0x07;
    /// Create.
    pub const CREATE: u8 = 0x08;
    /// Delete.
    pub const DELETE: u8 = 0x09;
    /// Multiple Service Packet.
    pub const MULTIPLE_SERVICE: u8 = 0x0A;
    /// Get Attribute Single.
    pub const GET_ATTRIBUTE_SINGLE: u8 = 0x0E;
    /// Read Tag (Logix).
    pub const READ_TAG: u8 = 0x4C;
    /// Write Tag (Logix).
    pub const WRITE_TAG: u8 = 0x4D;
    /// Read-Modify-Write Tag (Logix).
    pub const READ_MODIFY_WRITE: u8 = 0x4E;
    /// Read Tag Fragmented (Logix).
    pub const READ_TAG_FRAGMENTED: u8 = 0x52;
    /// Write Tag Fragmented (Logix).
    pub const WRITE_TAG_FRAGMENTED: u8 = 0x53;
    /// Get Instance Attribute List (Logix symbol and template lists).
    pub const GET_INSTANCE_ATTRIBUTE_LIST: u8 = 0x55;
    /// Forward Close (Connection Manager).
    pub const FORWARD_CLOSE: u8 = 0x4E;
    /// Unconnected Send (Connection Manager).
    pub const UNCONNECTED_SEND: u8 = 0x52;
    /// Forward Open (Connection Manager).
    pub const FORWARD_OPEN: u8 = 0x54;
    /// Large Forward Open (Connection Manager).
    pub const LARGE_FORWARD_OPEN: u8 = 0x5B;
}

/// Object class codes (16-bit).
pub mod class {
    /// Identity.
    pub const IDENTITY: u16 = 0x01;
    /// Connection Manager.
    pub const CONNECTION_MANAGER: u16 = 0x06;
    /// Logix program name (controller name) object.
    pub const PROGRAM_NAME: u16 = 0x64;
    /// Logix program.
    pub const PROGRAM: u16 = 0x68;
    /// Logix symbol (tag).
    pub const SYMBOL: u16 = 0x6B;
    /// Logix template (structure definition).
    pub const TEMPLATE: u16 = 0x6C;
    /// Logix wall clock time.
    pub const WALL_CLOCK: u16 = 0x8B;
    /// Logix trend.
    pub const TREND: u16 = 0xB2;
    /// Port.
    pub const PORT: u16 = 0xF4;
    /// TCP/IP Interface.
    pub const TCP_IP_INTERFACE: u16 = 0xF5;
    /// Ethernet Link.
    pub const ETHERNET_LINK: u16 = 0xF6;
}

/// General statuses (8-bit).
pub mod general_status {
    /// Success.
    pub const SUCCESS: u8 = 0x00;
    /// Connection failure (see extended status).
    pub const CONNECTION_FAILURE: u8 = 0x01;
    /// Insufficient resource.
    pub const RESOURCE_UNAVAILABLE: u8 = 0x02;
    /// Invalid parameter value.
    pub const INVALID_VALUE: u8 = 0x03;
    /// Path segment error (Logix: IOI syntax error).
    pub const PATH_SEGMENT_ERROR: u8 = 0x04;
    /// Path destination unknown.
    pub const PATH_DESTINATION_UNKNOWN: u8 = 0x05;
    /// Partial transfer: more data follows (Logix: insufficient packet space).
    pub const INSUFFICIENT_PACKETS: u8 = 0x06;
    /// Service not supported.
    pub const SERVICE_NOT_SUPPORTED: u8 = 0x08;
    /// Invalid attribute value.
    pub const INVALID_ATTRIBUTE_VALUE: u8 = 0x09;
    /// Object state conflict.
    pub const OBJECT_STATE_CONFLICT: u8 = 0x0C;
    /// Privilege violation (Logix: permission denied).
    pub const PRIVILEGE_VIOLATION: u8 = 0x0F;
    /// Device state conflict.
    pub const DEVICE_STATE_CONFLICT: u8 = 0x10;
    /// Reply data too large.
    pub const REPLY_DATA_TOO_LARGE: u8 = 0x11;
    /// Not enough data.
    pub const NOT_ENOUGH_DATA: u8 = 0x13;
    /// Attribute not supported.
    pub const ATTRIBUTE_NOT_SUPPORTED: u8 = 0x14;
    /// Too much data.
    pub const TOO_MUCH_DATA: u8 = 0x15;
    /// Object does not exist.
    pub const OBJECT_DOES_NOT_EXIST: u8 = 0x16;
    /// Embedded service error (a multi-service packet with a failed service).
    pub const EMBEDDED_SERVICE_ERROR: u8 = 0x1E;
    /// Invalid parameter.
    pub const INVALID_PARAMETER: u8 = 0x20;
    /// Invalid IOI (path).
    pub const INVALID_IOI: u8 = 0x26;
    /// General error (Logix: see the extended status).
    pub const GENERAL_ERROR: u8 = 0xFF;
}

/// Extended statuses (16-bit), the first word after a general status.
pub mod extended_status {
    /// Connection Manager: connection in use or duplicate Forward Open.
    pub const CONNECTION_IN_USE: u16 = 0x0100;
    /// Connection Manager: connection not found (Forward Close).
    pub const CONNECTION_NOT_FOUND: u16 = 0x0107;
    /// Logix, after 0xFF: wrong data type.
    pub const WRONG_DATA_TYPE: u16 = 0x0007;
    /// Logix, after 0xFF (and 0x0F): privilege failure.
    pub const PRIVILEGE_FAILURE: u16 = 0x2100;
    /// Logix, after 0xFF: no password issued.
    pub const NO_PASSWORD_ISSUED: u16 = 0x2103;
    /// Logix, after 0xFF: address out of range.
    pub const ADDRESS_OUT_OF_RANGE: u16 = 0x2104;
    /// Logix, after 0xFF: access beyond end of the object.
    pub const BEYOND_END_OF_OBJECT: u16 = 0x2105;
    /// Logix, after 0xFF: data in use.
    pub const DATA_IN_USE: u16 = 0x2106;
    /// Logix, after 0xFF: the request's data type does not match the tag's.
    pub const TYPE_MISMATCH: u16 = 0x2107;
    /// Logix, after 0xFF: controller in upload or download mode.
    pub const UPLOAD_DOWNLOAD_MODE: u16 = 0x2108;
    /// Logix, after 0xFF: attempt to change the number of array dimensions.
    pub const DIMENSIONS_CHANGED: u16 = 0x2109;
    /// Logix, after 0xFF: invalid symbol name.
    pub const INVALID_SYMBOL_NAME: u16 = 0x210A;
    /// Logix, after 0xFF: symbol does not exist.
    pub const SYMBOL_DOES_NOT_EXIST: u16 = 0x210B;
}

/// PCCC statuses (8-bit, the STS byte).
pub mod pccc_status {
    /// Illegal command or format.
    pub const ILLEGAL_COMMAND: u8 = 0x10;
    /// Error code in the EXT STS byte.
    pub const EXTENDED: u8 = 0xF0;
}
