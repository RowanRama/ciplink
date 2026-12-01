//! OPC UA client driver (feature `opcua`): read, write, browse and subscribe on any OPC UA server over
//! `opc.tcp`, with security policy None, Basic256Sha256, Aes128_Sha256_RsaOaep or Aes256_Sha256_RsaPss (mode
//! None, Sign or SignAndEncrypt), anonymous or username/password identity, on the [session core](crate::session).
//! Built on the async-opcua crate (MPL-2.0); its tokio runtime is contained in each driver.
//!
//! Tags are NodeId strings: `ns=2;s=Line1.Speed`, `i=2258`, `ns=1;g=<guid>`, `ns=1;b=<base64>`, or
//! `nsu=<namespace uri>;s=Line1.Speed` (resolved through the server's namespace array).
//!
//! Values map onto [`Value`](crate::Value): Boolean `Bool`; SByte, Byte, Int16, UInt16, Int32, UInt32, Int64,
//! UInt64 `SInt`, `USInt`, `Int`, `UInt`, `DInt`, `UDInt`, `LInt`, `ULInt`; Float `Real`; Double `LReal`;
//! String, XmlElement, LocalizedText (its text), QualifiedName (its name), Guid, NodeId and ExpandedNodeId
//! `String`; DateTime an RFC 3339 UTC string; ByteString `Bytes`; StatusCode `UDInt`; arrays `Array` (a
//! matrix flattened). A result's `data_type` is the built-in type name (`"Double"`, `"Int32[3]"`,
//! `"Double[2,3]"`). Structures (ExtensionObject), DataValue and DiagnosticInfo values are not decoded: the
//! tag's error says so. A null value is an error of kind `Other`.

mod driver;
mod values;

pub use driver::{
    DEFAULT_PORT, OpcUaDriver, OpcUaNode, OpcUaOptions, SecurityMode, SecurityPolicy,
};
