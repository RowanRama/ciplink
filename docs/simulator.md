# Testing with the simulator

`ciplink-sim` is a simulated Logix, Micro800 or SLC 500 controller that speaks real EtherNet/IP over TCP. Point any
driver, in any language, at it to test without a PLC. It answers reads and writes (packed, fragmented and by
instance ID), the tag list upload, online edits, descriptions, the clock, trends, ListIdentity, the Port object and
a backplane of modules. All of ciplink's own tests run against it.

It is built from the repository (it isn't published as a package):

```sh
git clone https://github.com/RowanRama/ciplink
cd ciplink
cargo run -p ciplink-sim -- --config tools/sim/wiki_controller.json --port 44818
```

It prints `listening on 127.0.0.1:44818` once ready. Then connect to `127.0.0.1`:

```python
from ciplink import LogixDriver

with LogixDriver("127.0.0.1") as plc:
    print(plc.read("Counter", "Tank", "Recipe{10}"))
```

`tools/sim/wiki_controller.json` holds the tags used in this wiki's examples (`Counter`, `Tank`, `Recipe`, `Motor`,
`Message`, `Flags`, `Status` and `Program:MainProgram.Step`), so every example runs against it once the IP address
is changed to `127.0.0.1`.

## Options

```text
ciplink-sim [--config FILE] [--host HOST] [--port PORT] [--udp ADDR] [--exit-on-eof]
```

| Option | Meaning |
|---|---|
| `--config FILE` | the controller to simulate (JSON); without it, a Logix controller with no tags |
| `--host`, `--port` | where to listen (default `127.0.0.1:44818`); port 0 picks a free port, printed on start |
| `--udp ADDR` | also answer ListIdentity over UDP, e.g. `127.0.0.1:44818` |
| `--exit-on-eof` | exit when standard input closes (for test harnesses) |

Port 44818 may already be taken by FactoryTalk Linx or RSLinx. Then use another port and add it to the path:
`LogixDriver("127.0.0.1:44819")`.

## Controller files

A controller file lists the data types, the controller and program tags with their values, the identity, and
optionally the modules in the chassis and the devices on its network. `tools/sim/` has examples:
`example_controller.json` (every data type), `example_micro800.json` and `example_slc.json` (data files).

```json
{
  "kind": "logix",
  "program_name": "Line2",
  "types": [
    {"name": "TankData", "members": [{"name": "Level", "type": "REAL"}, {"name": "Setpoint", "type": "REAL"}]}
  ],
  "tags": [
    {"name": "Counter", "type": "DINT", "value": 42, "descriptions": {"": "Parts made this shift"}},
    {"name": "Tank", "type": "TankData", "value": {"Level": 50.0, "Setpoint": 75.5}},
    {"name": "Recipe", "type": "DINT", "dims": [10], "value": [1, 2, 3]}
  ],
  "programs": [
    {"name": "MainProgram", "tags": [{"name": "Step", "type": "DINT", "value": 3}]}
  ]
}
```

To simulate a real project, convert a Studio 5000 L5X export:

```sh
python tools/sim/l5x_to_config.py project.L5X -o controller.json
```

It takes the data types (UDTs, string types, AOIs), the controller and program tags with their values, the programs
and the tasks.

## Changing it during a test

Standard input takes one JSON command per line and answers each with one JSON line, `{"ok": result}` or
`{"error": message}`, so a test can change the controller between requests:

| Command | Does |
|---|---|
| `{"cmd": "value", "path": "Tank.Level"}` | returns a tag's value (SLC: `"N7:0"`) |
| `{"cmd": "set", "path": "Counter", "value": 5}` | sets it |
| `{"cmd": "add_tag", "program": null, "tag": {...}}` | an online edit adding a tag |
| `{"cmd": "remove_tag", "program": null, "name": "Counter"}` | an online edit removing one |
| `{"cmd": "bump"}` | bumps the tag table version |
| `{"cmd": "fault", "fault": {"drop_replies": 1}}` | injects a fault: `drop_replies`, `delay_ms`, `refuse_connections`, `tag_status`, `service_status` |
| `{"cmd": "clear_faults"}` | clears them |
| `{"cmd": "requests"}` | the requests received so far |

## Testing a driver from Rust

In a Rust test the simulator runs in the same process: `Simulator::new(config)` (or `Simulator::from_json`) and
`LogixDriver::with_connector(path, options, sim.connector())` connect a driver without sockets, and
`sim.serve("127.0.0.1:0")` serves it over TCP. Besides values and faults, it has hooks that let a test see and
control what the driver does to the controller. `crates/ciplink-sim/tests/driver_hooks.rs` uses each one to test
ciplink's driver.

| Hook | For |
|---|---|
| `LogixConfig::memory_len`, `TagConfig::at`, `TagConfig::bit` | tags at known offsets of one controller memory; overlapping tags and bit aliases |
| `TypeConfig::explicit`, `MemberConfig::at`, `bit`, `hidden` | a data type with an exact layout, such as a predefined type |
| `Logix::type_layout` | the layout the simulator stores, to compare with what a driver decoded |
| `Logix::swap_memory`, `Logix::memory_len` | lend the test's own bytes as the controller memory, or take a copy |
| `Simulator::set_deferred`, `pending`, `service` | hold requests until the test answers them, and report the bytes each write changed |
| `Simulator::wait_pending`, `shutdown` | sleep until a request waits; stop without answering anything more |
| `Fault::from_json` | a fault from the JSON the binary's `fault` command takes |
| `Logix::set_clock_us` | a fixed controller clock |
| `Simulator::set_identity_status` | the identity status word (mode, key and fault bits) and the ListIdentity state |
| `LogixConfig::trends` | `false` answers every trend request with 0x08 (service not supported) |

### Placed tags

With `memory_len`, tags placed with `at` lie at that byte offset of one memory (tags without `at` come after it).
Placed tags may overlap, so a tag at the offset of another is an alias that shares its bytes, and a BOOL with `bit`
is one bit of the byte at its offset:

```rust
let config = LogixConfig { memory_len: Some(16), ..LogixConfig::default() }
    .with_tag(TagConfig::new("word", "DINT").at(0))
    .with_tag(TagConfig::new("low", "SINT").at(0))          // the low byte of word
    .with_tag(TagConfig::new("flag", "BOOL").at(1).bit(5)); // bit 13 of word
```

A placed BOOL stores 0 or 1 whatever byte is written, as a controller does. In JSON these are `"memory_len"` on the
controller and `"at"` and `"bit"` on a tag.

### Explicit layouts

`TypeConfig::explicit(name, size, members)` uses each member's offset (and a BOOL's bit) as given, instead of the
Logix layout rules, and may take a template ID up to 0xFFF. Above 0xEFF the type reports as predefined, like TIMER
or MESSAGE. A hidden member is in the template but cannot be read by name and is left out of values. The simulator
does not tell a driver which members are hidden, so name them as a controller does: `CTL` or `Control` in a
predefined type, or a name starting with `ZZZZZZZZZZ` or `__`.

```rust
let timer_like = TypeConfig {
    template_id: Some(0xF40),
    ..TypeConfig::explicit("TMRLIKE", 12, [
        MemberConfig::new("CTL", "DINT").at(0).hidden(),
        MemberConfig::new("PRE", "DINT").at(4),
        MemberConfig::new("ACC", "DINT").at(8),
        MemberConfig::new("EN", "BOOL").at(3).bit(7),
        MemberConfig::new("DN", "BOOL").at(3).bit(5),
    ])
};
let layout = sim.with_logix(|l| l.type_layout("TMRLIKE")).unwrap().unwrap();
assert_eq!(plc.data_types()[&Some("TMRLIKE".into())].template.structure_size, layout.size);
```

In JSON a type takes `"size"` and `"template_id"`, a member `"offset"`, `"bit"` and `"hidden"`.

### Deferred requests

`sim.set_deferred(true)` holds every request until the test calls `sim.service(&mut memory, max_frames)`, which
answers up to `max_frames` of them, oldest first, with `memory` lent as the controller memory (it must be
`memory_len()` long). It returns a `Serviced`: the number of requests answered, the `(offset, len)` ranges that
writes changed, and the value of any clock set. So a test can check exactly which bytes a write touched, hold a
request past the driver's timeout, or answer a driver's packets one at a time. A deferred driver waits for its
answer, so run it on a thread of its own:

```rust
let plc = LogixDriver::with_connector("192.0.2.1", options, sim.connector())?;
plc.open()?;                                   // answered at once
sim.set_deferred(true);
let client = std::thread::spawn(move || plc.write(&[("word.3", Value::Bool(true))]));
let mut memory = vec![0xA5; 16];
let mut writes = Vec::new();
while !client.is_finished() {
    writes.extend(sim.service(&mut memory, usize::MAX)?.writes);
    std::thread::sleep(Duration::from_millis(1));
}
assert_eq!(writes, [(0, 4)]);                  // a read-modify-write of the DINT
assert_eq!(memory[0], 0xAD);                   // only bit 3 changed
```

`sim.pending()` says whether a request is waiting, and `sim.wait_pending(timeout)` sleeps until one does (it
returns false at once when the simulator is not deferring). `set_deferred(false)` answers every waiting request from
the simulator's own memory. TCP connections are deferred too; UDP ListIdentity is answered at once.

A host that lends its own memory for good (an emulator serving its tags) stops with `sim.shutdown()`, never with
`set_deferred(false)`: under one lock it drops every waiting request without an answer and makes every later
request, deferred or not, on any connection, close its connection unanswered. So no client is ever answered from
the simulator's own memory, which is not the host's. It is final; drop the servers after it.

### Clock and identity

`sim.with_logix(|l| l.set_clock_us(Some(us)))` fixes the controller clock, so `get_plc_time` returns exactly `us`
and a `set_plc_time` moves it to the value set; `None` goes back to the host clock.
`sim.set_identity_status(status, state)` sets the identity status word, whose bytes the driver decodes into the
keyswitch position (`0x3060` is REMOTE RUN, `0x2070` PROG), and the state byte of ListIdentity.

### From Python

`ciplink.sim.LogixSim` is the same simulator in a Python process, for a Python host that emulates a controller
(its own tag storage and logic) and wants HMI and tag clients to see a ControlLogix. The config is the JSON above,
as a dict, JSON text or a file path. Deferred by default, every request waits until the host calls `service(image)`,
where `image` is a writable buffer (`bytearray`, `memoryview`, numpy, `mmap`) of exactly `memory_len` bytes that the
host owns. Requests read it, the ranges they write are copied back into it, and `service` returns them:

```python
from ciplink.sim import LogixSim, REMOTE_RUN

with LogixSim(config) as sim:                       # config: placed tags, explicit layouts, memory_len
    sim.serve("127.0.0.1", 44818)                   # udp=True also answers ListIdentity over UDP
    sim.set_identity_status(*REMOTE_RUN)
    image = bytearray(sim.memory_len)
    while running:
        if sim.wait_pending(0.05):                  # sleeps without the GIL until a request waits
            encode_tags(image)
            sim.set_clock_us(host_clock_us())
            done = sim.service(image)               # {"requests", "writes": [(offset, len)], "clock_set_us"}
            for offset, length in done["writes"]:
                decode_tags(image, offset, length)
```

`tag_region(name, program)` and `type_layout(name)` report where the simulator placed a tag and how it laid out a
type, to check against the host's own layout. `service` and `wait_pending` release the GIL; a client in the same
process (`ciplink.LogixDriver`) runs on another thread. `stop()` (also the end of the `with`) calls `shutdown`, so a
request waiting when the host stops is never answered from the simulator's own memory. `value`, `set_value`,
`inject` and `clear_faults` are the binary's commands. The wheels include it; a source build needs the `sim`
feature of `crates/ciplink-py`. `crates/ciplink-py/tests/test_sim.py` shows each part.

## Modbus

A config whose `"kind"` is `"modbus"` makes the simulator a Modbus device (port 502 unless `--port` is given):
units with coils, discrete inputs, holding and input registers, optional holes (ranges that answer exception 02),
functions 1-6, 8, 15, 16, 22 and 43/14 (device identification), and exception 01 for anything else.

```sh
cargo run -p ciplink-sim -- --config tools/sim/example_modbus.json --port 5020                  # Modbus TCP
cargo run -p ciplink-sim -- --config tools/sim/example_modbus.json --port 5021 --framing rtu    # RTU over TCP
```

Connect with `ModbusDriver("tcp://127.0.0.1:5020", "tools/sim/example_modbus_map.csv")` or
`rtu+tcp://127.0.0.1:5021`. See [Modbus TCP and RTU](modbus.md). Its standard input commands:

| Command | Does |
|---|---|
| `{"cmd": "registers", "unit": 1, "area": "holding", "address": 0, "count": 2}` | returns registers (`holding` or `input`) |
| `{"cmd": "set_registers", "unit": 1, "area": "holding", "address": 0, "values": [1, 2]}` | sets them |
| `{"cmd": "bits", "unit": 1, "area": "coil", "address": 0, "count": 3}` | returns coils or discrete inputs (`coil`, `discrete`) |
| `{"cmd": "set_bits", "unit": 1, "area": "coil", "address": 0, "values": [true]}` | sets them |
| `{"cmd": "fault", "fault": {"no_reply": 2}}` | injects a fault: `drop_replies`, `delay_ms`, `refuse_connections`, `close_connections`, `no_reply` (a silent unit), `exception` (`{"unit", "function", "code"}`), `bad_crc` |
| `{"cmd": "clear_faults"}` | clears them |
| `{"cmd": "requests"}` | the requests received so far |

## OPC UA

A config whose top-level key is `"opcua"` makes the simulator an OPC UA server (port 4840 unless `--port` is given),
with endpoints for security None and Basic256Sha256 (Sign and SignAndEncrypt); it trusts any client certificate.
After `listening on` it prints `endpoint opc.tcp://HOST:PORT/` and `namespace N`, the namespace index of its
variables.

```sh
cargo run -p ciplink-sim -- --config tools/sim/example_opcua.json --port 4841
```

Connect with `OpcUaDriver("opc.tcp://127.0.0.1:4841/")`. See [OPC UA client](opcua-client.md). The config:

```json
{"opcua": {
  "namespace": "urn:ciplink:sim",
  "users": {"operator": "secret"},
  "anonymous": true,
  "variables": [
    {"name": "Line1.Speed", "type": "Double", "value": 1.5},
    {"name": "Line1.Recipe", "type": "Int16", "value": [1, 2, 3]},
    {"name": "Line1.Locked", "type": "UInt16", "value": 7, "writable": false},
    {"name": "Line1.Any", "type": "Int32", "value": 5, "untyped": true}
  ],
  "max_nodes_per_read": 100,
  "max_nodes_per_write": 100
}}
```

A variable `Line1.Speed` is the node `ns=N;s=Line1.Speed`, organized by the folder `ns=N;s=Line1` under the Objects
folder. Types are the OPC UA built-in names (Boolean, the integer types, Float, Double, String, DateTime as RFC 3339
text, ByteString as hex text); a JSON array makes an array variable; an `untyped` variable declares the DataType
BaseDataType. `max_nodes_per_read` and `max_nodes_per_write` (optional) set the server's operation limits. Clients connect through a relay, so the
simulator can cut every connection while keeping the sessions (to test reconnecting with session reactivation). Its
standard input commands:

| Command | Does |
|---|---|
| `{"cmd": "value", "name": "Line1.Speed"}` | returns a variable's value |
| `{"cmd": "set", "name": "Line1.Speed", "value": 2.5}` | sets it; monitored items report the change |
| `{"cmd": "fault", "fault": {"close_connections": true}}` | injects a fault: `close_connections`, `refuse_connections` |
| `{"cmd": "clear_faults"}` | clears them |

In Rust, `ciplink_sim::opcua::OpcUaSim::serve` runs the same server in the test process; its `restart` restarts the
server as a power cycle would (every session and subscription gone, the configured values back).

## S7comm-plus

A config whose top-level key is `"s7plus"` makes the simulator a Siemens S7-1500 over S7comm-plus with TLS (port 102
unless `--port` is given). It makes a self-signed certificate at start and prints its SHA-256 as
`fingerprint XX:XX:...` after `listening on`, so a test can pin it.

```sh
cargo run -p ciplink-sim -- --config tools/sim/example_s7plus.json --port 1102
```

Connect with `S7PlusDriver("127.0.0.1:1102")`. See [Siemens S7-1500 and S7-1200](s7plus.md). Besides `types`
(UDTs), `dbs` and `areas`, the config takes `fbs` (function blocks by name, with `members`: a DB or FB member whose
type is an FB name is an FB instance), a `comment` per data block (its block comment), and
`max_struct_array_bytes` (a whole array of structures larger than this is refused with item error -47, as a CPU
refuses a large one; its elements still read). Its standard input commands:

| Command | Does |
|---|---|
| `{"cmd": "value", "path": "Line1.Conveyor.Speed"}` | returns a tag's value |
| `{"cmd": "set", "path": "Line1.Count", "value": 5}` | sets it |
| `{"cmd": "fault", "fault": {"drop_replies": 1}}` | injects a fault: `delay_ms`, `drop_replies`, `close_connections`, `refuse_connections`, `item_error` (`{"tag", "code"}`), `error_pdu`, `system_event`, `negative_item_errors` |
| `{"cmd": "clear_faults"}` | clears them |
| `{"cmd": "change_program"}` | changes the program, as a download would |
| `{"cmd": "requests"}` | the requests received so far |
| `{"cmd": "fingerprint"}` | the certificate's SHA-256 |

## Classic S7

A config whose top-level key is `"s7"` makes the simulator a classic S7 CPU over S7comm (ISO-on-TCP, port 102
unless `--port` is given): I, Q and M areas, data blocks, timers and counters as raw bytes, with its own codec
(independent of the driver's). Its options: `pdu_size` (largest PDU it negotiates, 480), `tpdu` (largest COTP
TPDU, 1024), `max_amq`, `remote_tsap` (the only called TSAP it accepts; for any other it closes the connection
without a reply, as an S7-1500 does), `put_get` (false answers reads and writes with error 0x8104, as a CPU without
PUT/GET), `read_szl` (false answers every Read SZL with an error, as a LOGO! or S7-200 may), the identity it reports in SZL (`order_number`,
`firmware`, `module_type`, `module_name`, `station_name`, `plant`, `serial_number`), `inputs`, `outputs`,
`markers` (`{"size": n, "data": {"offset": "hex"}}`), `timers`, `counters` (how many) and `dbs`
(`[{"number": 1, "size": 64, "data": {"0": "3fc00000"}}]`).

```sh
cargo run -p ciplink-sim -- --config tools/sim/example_s7.json --port 1102
```

Connect with `S7Driver("127.0.0.1:1102")`. See [Siemens S7 (classic S7comm)](s7.md). Its standard input commands:

| Command | Does |
|---|---|
| `{"cmd": "bytes", "area": "DB", "db": 1, "start": 0, "count": 4}` | returns bytes of an area (`I`, `Q`, `M`, `DB` with `db`, `T`, `C`; timers and counters are 2 bytes each) |
| `{"cmd": "set_bytes", "area": "M", "start": 10, "values": [0, 7]}` | sets them |
| `{"cmd": "fault", "fault": {"drop_replies": 1}}` | injects a fault: `delay_ms`, `drop_replies`, `close_connections`, `refuse_connections` (a COTP DR), `item_error` (`{"area", "db", "code"}`: every item of that area fails with the return code), `header_error` (`{"class", "code"}`: reads and writes fail with that error in the header) |
| `{"cmd": "clear_faults"}` | clears them |
| `{"cmd": "requests"}`, `{"cmd": "connections"}` | the requests received so far, the connections open now |
