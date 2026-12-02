# JSON shapes of the core types

One codec: the public core types implement serde (`Serialize`, and `Deserialize` where a binding passes them in),
and every layer that speaks JSON uses it. The C ABI (`crates/ciplink-ffi`) returns `serde_json` of these types;
the tag server's `/stats` session block is `SessionStats`. A new binding (Go, Java, Node) should parse these shapes
rather than invent its own. serde is always on (no feature flag).

| Type | JSON |
|---|---|
| `Value` | `true`/`false`; integers as numbers (full 64-bit range); REAL/LREAL as numbers, non-finite `{"$float": "NaN" \| "Infinity" \| "-Infinity"}`; strings; raw bytes `{"$bytes": "<lowercase hex>"}`; arrays; structures as objects in member order. Parsing: integers become `LInt` (`ULInt` above `i64::MAX`), other numbers `LReal`, `null` is an error |
| `TagResult` | `{"tag", "value", "type", "error"}` (`data_type` is `type`) |
| `TagError` | `{"message", "kind", "status", "ext", "comm"}` |
| `ErrorKind`, `CommKind` | their `as_str()` names (`"not_found"`, `"queue_full"`) |
| `Error` (serialize only) | `{"type": "comm" \| "data" \| "buffer_empty" \| "response" \| "request", "message", "kind", "comm", "status", "ext"}`; `message` is `Error::message()` (`"buffer empty"` for `BufferEmpty`) |
| `ConnectionState` | `"closed"`, `"connected"`, `"reconnecting"` |
| `ConnectionEvent` (serialize only) | `{"event": "connected"}`, `{"event": "disconnected", "error", "comm"}`, `{"event": "reconnecting", "attempt", "delay", "error", "comm"}` |
| `SessionStats` (serialize only) | its fields, `state_duration` as `state_seconds`; durations in seconds, `last_error_time` in seconds since the Unix epoch, null when absent |
| `CipOptions`, `LogixOptions`, `SessionOptions`, `SubscribeOptions`, `TrendOptions`, `S7PlusOptions`, `ModbusOptions`, `S7Options`, `OpcUaOptions` | flat objects of their fields, durations in seconds, missing keys default; `LogixOptions` has the `CipOptions` keys at its top level; `ModbusOptions.map` is left out and `word_order` is `"ABCD"` text; `OpcUaOptions` paths are strings, `security_policy` / `security_mode` their variant names (`"Basic256Sha256"`, `"SignAndEncrypt"`), and `password` is read but never written |
| `ModuleIdentity`, `ListIdentity` (serialize only) | the Python dict's keys; `status` as `{"$bytes": ...}`; `ListIdentity` has the identity keys at its top level |
| `S7Tag`, `S7Symbol` (serialize only) | their fields, `type_name` as `type`; `S7Kind` snake case |
| `S7Type`, `CpuInfo` (serialize only) | their fields |
| `s7::CpuInfo` (classic S7, `ciplink_get_plc_info`) | `{"order_number", "firmware", "module_type", "module_name", "station_name", "serial_number", "pdu_size"}`, null for what the CPU does not report |
| `OpcUaNode` (serialize only, `ciplink_opcua_browse`) | `{"node_id", "browse_name", "display_name", "node_class", "data_type"}`; `data_type` is null except on variables |
| a pull-subscription batch (`ciplink_subscription_next`) | `{"results": [TagResult...], "dropped": n}`, `dropped` the changes replaced before they were taken (Rust `Changes`) |
| `DeviceInfo` | its fields |
| `ControllerInfo` (serialize only) | the identity's keys (`status` as `$bytes`), `keyswitch`, `name`, `programs` (`{name: {"instance_id", "routines"}}`), `tasks` (`{name: {"instance_id"}}`), `modules` (`{name: {"slots": {slot: {"types"}}, ...}}`), each only when known |
| `PlcInfo` (serialize only) | the identity's keys and `keyswitch` |
| `TagDef`, `MemberInfo`, `DataType`, `TagDefinition`, `Symbol`, `TemplateMakeup` (serialize only) | the Python driver's dicts without type classes (keys and order in `logix::types::WithProbes`'s docs); an atomic `data_type` is its type name, a structure's is the data type object. `WithProbes::new(value, &defs.probes)` (one `driver.definitions()` snapshot, so the probes match the types) adds each probed AOI's `aoi` entry, as `tags`, `data_types`, `get_tag_info` and `get_tag_list` show it; a `data_types` key of an unnamed structure is `"null"` |
| `AoiProbe` (serialize only) | `{"whole_read", "readable", "refused"}` |
| trend reads and adapter events | built by `crates/ciplink-ffi` (`ciplink_trend_read`, `ciplink_trend_info`, `ciplink_adapter_next_event`, `ciplink_adapter_addresses`); their shapes are in the doc comments of `ciplink.h` |
| `MapTag` (serialize only) | `{"name", "area", "address", "bit", "type", "cip_type", "count", "order", "unit", "scale", "offset", "units", "description", "writable"}` |

## What the C ABI changed

The C ABI's JSON is the same keys and values as its old hand-written encoders, with these differences:

- Floats are formatted by `serde_json` (shortest round-trip digits) instead of Rust's `{:?}`: `1e100` is now
  `1e+100`. Same number, still always with `.` or `e`; the C++ and C# parsers read both.
- Tag result `error` objects and connection events gained a `comm` key (the `CommKind`, or null).
- `ciplink_info`'s `status` is `{"$bytes": ...}` like `ciplink_get_plc_info`'s (it was a list of two ints): a fix,
  one shape for the identity everywhere.
- `ciplink_tags`, `ciplink_data_types`, `ciplink_tag_info` and `ciplink_tag_list` are byte-identical: the tag
  model serializes to the dicts the core used to build as Python objects.

## Python

The core has no Python object model. `crates/ciplink-py` builds `tags`, `data_types` and `tags_json` itself
(`defs.rs`, with type classes and shared dicts), `info` from `ControllerInfo`, and `get_tag_info` from the serde
shape with `pythonize`.

The option objects the C constructors take are still parsed by the C ABI's own code, which keeps its range checks and
error messages (`option connection_size must be 1 to 65535`); the same keys deserialize into the option types.
