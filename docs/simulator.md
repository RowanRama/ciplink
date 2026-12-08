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
