# The tag server

`ciplink-server` owns the PLC connections of a site and serves tag values to web apps over a WebSocket: each PLC
gets one connection and one poll loop, however many screens are open. It is the Rust port of the Python
ciplink-tagserver 0.4: the same config files, protocol and HTTP API, so `@ciplink/react` apps and existing configs
work unchanged.

One thing differs from the Python server: BYTE, WORD, DWORD and LWORD values are lists of bools (as ciplink reads
them), typed `boolean[]` with `.bit(n)` by `types`.

## Run it

The `ciplink-server` command comes with the Python package (`pip install ciplink`), with `cargo install
ciplink-server`, and as an executable per platform on the [releases page](https://github.com/RowanRama/ciplink/releases).

```sh
ciplink-server run --config tagserver.toml          # real PLCs
ciplink-server run --config tagserver.toml --mock   # simulated values from each PLC's mock_tags file
ciplink-server dump-tags --config tagserver.toml --plc PLC1 --out PLC1_tags.json
ciplink-server types --url http://127.0.0.1:8765 --token T --out src/plc.ts
ciplink-server service install --config C:\TagServer\tagserver.toml   # Windows: start at boot (administrator)
```

`--log-file FILE` on `run` logs to a file (rotated at 10 MB, 5 kept) instead of the console.

It also runs inside a program, on threads of its own, until it is stopped. `host` and `port` override the config
file's (port 0 picks a free port); stopping it releases pressed momentary buttons, closes the PLC connections and
flushes the audit log. HTTP requests still in progress get 5 s to finish; then their connections are dropped.

=== "Python"

    ```python
    from ciplink.server import TagServer

    with TagServer("tagserver.toml", mock=True, port=0) as server:
        print("listening on", server.address)       # ('127.0.0.1', 51234)
        input("Enter stops the server")
    ```

=== "Rust"

    ```rust
    let config = ciplink_server::load_config("tagserver.toml".as_ref())?;
    let server = ciplink_server::ServerHandle::start(config, ciplink_server::factory(false))?;
    println!("listening on {}", server.addr());
    server.stop()?;
    ```

    Add the `ciplink-server` crate (`cargo add ciplink-server`); `factory(true)` serves mock values.

=== "C#"

    ```csharp
    using Ciplink;

    using var server = new TagServer("tagserver.toml", mock: true, port: 0);
    Console.WriteLine($"listening on {server.Address}");
    Console.ReadLine();
    server.Stop();
    ```

=== "C++"

    ```cpp
    #include <iostream>
    #include "ciplink.hpp"

    ciplink::Server server("tagserver.toml", /*mock*/ true, std::nullopt, /*port*/ 0);
    std::cout << "listening on " << server.address() << "\n";
    std::cin.get();
    server.stop();
    ```

=== "C"

    ```c
    #include <stdio.h>
    #include "ciplink.h"

    CiplinkServer *server = NULL;
    if (ciplink_server_start("tagserver.toml", "{\"mock\": true, \"port\": 0}", &server) == CIPLINK_STATUS_OK) {
        char *address = NULL;
        ciplink_server_address(server, &address);
        printf("listening on %s\n", address);
        ciplink_string_free(address);
        getchar();
        ciplink_server_stop(server);     /* stops and frees it */
    } else {
        char *err = ciplink_last_error(NULL);
        fprintf(stderr, "%s\n", err);
        ciplink_string_free(err);
    }
    ```

An embedded server reports only its WebSocket address (`address`); with an `[opcua]` table give it a fixed
`port` rather than 0, so OPC UA clients know where to connect.

Web apps connect with the [`@ciplink/react`](https://www.npmjs.com/package/@ciplink/react) client. The rest of this
page is the config and protocol reference.

## Config

```toml
[server]
host = "127.0.0.1"      # localhost only by default
port = 8765
cycle_ms = 250          # poll period per PLC
audit_log = "audit.log" # JSON lines of every write attempt ("" for none)
tier2_period_s = 3      # each tier-2 tag is read about this often
grace_s = 10            # a tag leaving tier 1 stays at tier 2 this long
pages_file = "pages.json" # what each page showed, learned from the clients ("" to keep it in memory)
planner = true          # read structs whole when that saves reads (false to troubleshoot)
whole_max_bytes = 1500  # largest struct the planner reads whole
momentary_timeout_ms = 1000 # a pressed momentary tag with no hold this long is released
# limits (the defaults shown); see Limits
hello_timeout_ms = 10000      # a WebSocket that sends no hello this long is closed
idle_timeout_ms = 60000       # a WebSocket not heard from this long (pings unanswered) is closed
send_timeout_ms = 10000       # a WebSocket that does not take a message this long is closed
max_sessions = 100            # WebSockets open at once
max_subs_per_session = 100    # subscriptions per WebSocket
max_tags_per_sub = 10000      # tags per subscription
max_writes_per_session = 32   # writes of one WebSocket waiting for the PLC
# tls_cert = "server.pem"     # optional: serve HTTPS and wss:// (see TLS)
# tls_key = "server-key.pem"
# stats_token = "change-me-3"  # optional: /stats, /metrics and /status need it (see HTTP)

[plc.PLC1]
path = "192.168.1.10"                # a ciplink/pycomm3 path, e.g. "10.0.0.5/1/3"
tag_cache_file = "cache/PLC1.json"   # optional: fast restarts
mock_tags = "PLC1_tags.json"         # optional: used only with --mock

[plc.Line2]                          # a Siemens S7-1500 / S7-1200 (S7comm-plus over TLS)
protocol = "s7plus"                  # "logix" (default), "modbus", "s7plus" or "s7"
path = "192.168.1.20"
tls_fingerprint = "AB:CD:EF:..."     # optional: require this PLC certificate (SHA-256)

[decorator.setpoint]                 # see Decorators
writable = true

[plc.PLC1.udt.MotorData]
SpeedSP = "setpoint"

[token.viewer]
secret = "change-me-too"             # no write patterns: read-only

[token.hmi1]
secret = "change-me"
write = ["PLC1/Line1.*.SpeedSP", "PLC1/Program:Station1.Door*"]
```

**Modbus devices** (TCP, RTU on a serial port, or RTU over TCP gateways) take `protocol = "modbus"` and a map
file, the CSV that names the device's registers (see [Modbus TCP and RTU](modbus.md#map-file) for its columns):

```toml
[plc.Skid]
protocol = "modbus"                  # "logix" (the default), "modbus", "s7plus" or "s7"
path = "tcp://10.0.0.9?unit=1"       # or "rtu://COM3?baud=19200&parity=E", "rtu+tcp://10.0.0.20:4001"
map_file = "maps/skid.csv"           # required for Modbus
[plc.Skid.modbus]                    # optional driver options
max_gap = 0                          # most unrequested registers between two tags merged into one read (8)
word_order = "CDAB"                  # for rows without an order (ABCD)
socket_timeout = 2.0                 # reply timeout in seconds (1)
max_registers = 60                   # most registers per read, for picky devices (125); max_bits (2000)
write_multiple = false               # always FC15/FC16
keep_alive = 30                      # seconds idle before a keep-alive, 0 for none (30 over TCP, none on rtu://)
keep_alive_address = "hr0"           # keep-alive reads this instead of sending FC08
```

The server serves the map's tags with their types (`REAL`, `INT`, ...; `LREAL` for a scaled row, `STRING` for a
string) and their `description` column as the tag info's description (a rule's description wins). Element runs
the planner merges are read as elements, which the driver merges into the fewest Modbus requests. Writes follow
the usual checks (a rule must say `writable = true`), and a row with `writable = false` is also refused by the
driver (`access`); a bit of a holding register (`Horn`, `Status.5`) is written with FC22. `dump-tags` works
for Modbus PLCs too (it writes the map's tags).

**Classic S7 CPUs** (S7-300 / S7-400, or S7-1200 / S7-1500 with PUT/GET; see
[Siemens S7 (classic S7comm)](s7.md)) take `protocol = "s7"`. They have no symbol table, so `[plc.X.s7.tags]`
names their addresses:

```toml
[plc.Press]
protocol = "s7"
path = "192.0.2.30"
[plc.Press.s7]                       # optional driver options
rack = 0
slot = 2                             # an S7-300 (1 on an S7-1200 / S7-1500)
# connection_type, remote_tsap, local_tsap, pdu_size, max_items and socket_timeout as the driver's;
# keep_alive in seconds, 0 for none (30)
[plc.Press.s7.tags]                  # name = address
Speed = "DB1.DBD0:REAL"
Recipe = "DB2.DBB0:STRING[20]"
Running = "Q0.0"
```

The server serves the named tags (`Press/Speed`) with their types; names ignore case, as everywhere in the
server. Other names are read as addresses (`Press/MW10`) but are not in the tag list. An element of a named array
is its name and an index from 0 (`Press/Counts[2]` for `Counts = "DB1.DBW0:INT{3}"`; past the end it is `missing`
with an `index out of range` message), and a bit of a named integer or bit string is its name and the bit
(`Press/Status.3`, `Press/Counts[2].15`; bit 0 is the least significant). The read planner is not used for it.

An `s7plus` PLC serves its data blocks and I/Q/M tags by their TIA names (`Line2/Line1.Conveyor.Speed`);
a data block's comment is the description of the data block's own name only (quoted or in any case; members
have none, and a whole data block is not readable, so a client sees the comment only when it subscribes to that
name), and the read planner is not used for it (reads
are batched by the PLC's item limit). A data block's own name reads as `missing` (its members are what is read)
and is never learned by a page. The arrays keep their declared lower bounds: `Reals[1]` is the first element of
an `Array[1..3]`, and `/tags` gives the bounds as `lower`. A name the PLC does not have makes the driver browse the
PLC again, at most once a minute, so members added by a download are served without a restart (the tag list is
reloaded, as after an online edit on a Logix PLC).

The config is checked at startup, and a mistake stops the server with a message naming it: an unknown key in
`[server]`, `[plc.X]`, `[token.X]`, `[opcua]` or `[mqtt]`, or an unknown top-level table such as `[plcs.X]` (a typo would otherwise be
silently ignored), an empty token secret, two tokens with the same secret, a zero `cycle_ms`,
`momentary_timeout_ms` or limit, a negative `grace_s`, an `[mqtt]` tag of an unknown PLC or a
`write_token` that is not a token, a bad `path` or `tls_fingerprint` of an `s7plus` or `s7` PLC, a bad
`[plc.X.s7]` or `[plc.X.modbus]` table, or a key of another driver on an `s7plus` or `s7` PLC (`tag_cache_file`,
`map_file`, `[plc.X.modbus]`, `[plc.X.s7]` on `s7plus`, `tls_fingerprint` on `s7`).

Relative file paths are relative to the config file. A complete example is
the Test Bench example of [ciplink-tagserver](https://github.com/RowanRama/ciplink-tagserver/tree/main/examples/bench).

**Tag names** are qualified as `<plc>/<tag>`, e.g. `PLC1/Program:Main.Speed` (a slash cannot appear
in a Logix tag name). With exactly one PLC configured, unqualified names mean that PLC.

**Patterns** (token write patterns, and the fallback rules and poll groups) ignore case; `*` matches any run
of characters (dots and brackets too), `?` one character, everything else is literal: `Tank[*].Level` matches
`Tank[3].Level`. Rule and group patterns match the tag inside its PLC (`Tank[3].Level`); token write patterns
match the qualified name (`PLC1/Tank[3].Level`). `match` may be one pattern or a list.

## Decorators

The recommended way to give tags their settings. A decorator is a named bundle of settings, defined once and
attached to UDT members (every instance in the controller) or to tag paths:

```toml
[decorator.temperature]
units   = "°C"
rate_ms = 1000

[decorator.speed]
units = "rpm"
min   = 0
max   = 3000

[decorator.setpoint]
writable = true

[decorator.fast]
rate_ms = 250

[plc.PLC1.udt.MotorData]              # every MotorData member Temp and SpeedSP, wherever the UDT is used
Temp    = "temperature"
SpeedSP = { use = ["speed", "setpoint"], description = "Motor speed setpoint" }

[plc.PLC1.udt.PumpData]
Motor = "fast"                        # everything under Motor polled at 250 ms, except Temp (1000 ms)

[plc.PLC1.tags]
Pump1 = "fast"                        # a base tag
TankLevel = "temperature"             # an array: every element too
"Pumps[2].Motor.SpeedSP" = { max = 1500 }   # one element; "Pumps.Motor.SpeedSP" would be every element
"Program:Main.StatusWord" = { bits = { EStop = 0, DoorOpen = 1 } }
```

- **Fields**: `units`, `min`, `max`, `deadband`, `writable`, `rate_ms`, `description`, `bits`, `together`,
  `always` (see Rules for what each does). Unknown keys are logged and ignored.
- **An entry** is `"name"`, `["name", ...]` or `{ use = "name" | [...], <fields> }`. Decorators apply in list
  order (a later one wins), then the entry's own fields win over its decorators. A decorator name that is not
  defined is an error at startup, naming the place in the file.
- **`[plc.P.udt.UDT]`** applies to that member in every instance of the UDT: any tag, any array element, nested
  at any depth, program scopes too. UDT and member names ignore case. UDT types come from the controller, so
  these apply once the PLC is connected (and again after every tag table reload); until then only
  `[plc.P.tags]` entries and rules apply.
- **`[plc.P.tags]`** keys are tag paths: `Pump1`, `Program:Main.StatusWord`, `Pumps[2].Motor.SpeedSP`. Case and
  index spelling are ignored. A key with indexes applies to that element; the same key without them
  (`Pumps.Motor.SpeedSP`) applies to every element.
- **Closest wins.** `rate_ms` and `together` pass down from a struct or array to everything under it, and the
  setting closest to the tag wins. The other fields describe one value and never pass down to members, so a
  writable struct does not make its members writable. An array element does take its array's fields
  (`TankLevel[3]` is in °C).
- **At one node**, a `[tags]` key with indexes wins over one without, which wins over the `[udt]` entry.
- **Bits**: `X.3` takes `writable` from `X` unless set for the bit itself; bit names come from `X`'s `bits`.
  Names set by a `[udt]` entry resolve once the PLC connects; subscriptions made before then move to the bit.
- **`rate_ms`** works like a poll group (tier 1 only); `/stats` and info name it after the decorator that set
  it, or `"tag"` when set in the entry itself. Tags with the same name share the stats entry.
- **`always`** on a `[tags]` key reads that tag (every element for a key without indexes, such as
  `Pumps.Motor.Alarm`); on a `[udt]` member it reads every instance. Both expand once the controller's types
  are known.
- Fields still unset after the decorators come from the rules below, then the rate from the poll groups.


## Rules

The fallback to decorators, and how 0.3 configs set things: match patterns, read after the decorators.

```toml
[[plc.PLC1.rule]]
match    = "Bench.SpeedSP"
writable = true        # a setpoint: writes also need a token write pattern
min      = 0
max      = 1800
units    = "rpm"
description = "Spindle speed setpoint"   # else the controller's description, when ciplink can read it

[[plc.PLC1.rule]]
match    = "Bench.Speed"
deadband = 0.5         # changes smaller than this (vs the last value sent) are not sent

[[plc.PLC1.rule]]
match    = "Bench.StatusWord"
always   = true        # read at tier 1 even with no subscribers (alarms, logging); literal names only
bits     = { EStop = 0, DoorOpen = 1, Fault = 2 }   # Bench.StatusWord.EStop is Bench.StatusWord.0

[[plc.PLC1.rule]]
match    = "Bench.Recipe"
together = true        # members of this struct are always read in one read: no torn values across scans
```

- Several rules can match a tag. For each field, the first rule in the file that sets it wins, so put
  specific rules first. A decorator setting wins over any rule.
- An array element takes what its own rules leave unset from its array's rules (`Ints[2]` from `Ints`), as it
  does from its array's decorators: a writable array has writable elements.
- On an S7comm-plus PLC a TIA-quoted name (`"TestDB".Ints.Count`) is the same tag as its plain name: the same
  rules, writability and token write patterns apply.
- A bit `X.<n>` takes only `writable` from `X`'s rules; `min`, `max`, `units`, `deadband`, `bits` never
  apply to a bit.
- Bit names (`X.EStop`) work wherever a tag name does (sub, write, momentary). Values and acks are keyed by
  the name exactly as the client sent it. An unknown name reads as `missing`. On the S7 drivers a bit is a bit of
  an integer or bit string (BYTE, WORD, DWORD, LWORD, INT, ...): the server reads the word and takes the bit
  (bit 0 is the least significant). Writing one works on classic S7 only (see [Writes](#writes)).
- Unknown keys are ignored.

## Poll groups

The fallback to `rate_ms` in decorators: a tag with a decorator rate ignores the groups.

```toml
[[plc.PLC1.group]]
name    = "fast"
rate_ms = 50
match   = ["Bench.Axis.Position", "Bench.Axis.Velocity"]

[[plc.PLC1.group]]
name    = "slow"
rate_ms = 2000
match   = ["Tank[*].Temp"]
```

A group sets the poll rate of a tag **only while it is at tier 1** (on a loaded page, or `always`): polling a
tag nobody looks at faster is wasted. At tier 2 or 3 the group is ignored. The first matching group wins;
tags in no group are read every `cycle_ms`. The loop ticks at the smallest rate among `cycle_ms` and the
groups that have tier-1 tags, and each tick plans what is due together (a group tag due with the cycle's tags
shares their packets). `/stats`
shows `groups: {name: {rate_ms, tags, last_period_ms}}` per PLC: `tags` is 0 while no page shows them.

## Writes

Checked in this order, before anything is sent to the PLC; a rejected write's ack carries `kind`:

| check | kind |
|---|---|
| the name qualifies (no `{n}` element count, not a whole array: write `X[0]`; on an S7 PLC a list may be written to a whole array) and the message is well formed (a `value`) | `bad_request` |
| a token write pattern matches (as sent, or after bit-name resolution) | `not_allowed` |
| the tag's settings (decorators, else rules) say `writable = true` | `not_writable` |
| numbers (also inside lists and dicts) are within the written path's own `min`/`max` | `out_of_range` |
| no null anywhere in the value (`[null]`, `{"x": null}`); type and size, checked by ciplink per tag, nothing sent | `bad_value` |

On an S7 PLC (`s7plus` or `s7`) a list written to a whole array goes to the driver, which writes the array in
one go (a multi-dimensional one in row-major order) or refuses the arrays it can't write whole (arrays of
structures, of strings, BOOL arrays on S7comm-plus); the list is checked against the array's own settings, not its
elements'. A REAL or LREAL takes `"NaN"`, `"Infinity"` and `"-Infinity"`, the text a read sends for them, so a
client can write back what it read (a `min` or `max` refuses the infinity beyond it, and NaN). A bit of a word (`Status.3`, or a bit name) is written alone on a classic S7 PLC (the CPU's own bit
write) but refused with `bad_request` on S7comm-plus, which has no bit access to a word: writing the whole word
back would race the PLC's own writes to its other bits. Write the whole word, or use a BOOL; the same goes for a
momentary button on a bit.

A connection with `max_writes_per_session` writes still waiting for the PLC gets `busy` for the next one (the
release of a button the connection pressed is never refused; a release of one it did not press counts as a write). The PLC thread runs queued writes between the packets of a cycle, at
most four at a time, and in the idle time before the next tick (a write waits about one packet, not a whole
cycle, and a flood of writes never stops the polling), then reads the written tag back (a bit: its word) and publishes it. The ack is
`{"op":"ack","id":N,"ok":true,"error":null,"kind":null,"value":<read-back>}`. A write while the PLC is not
connected fails at once with `refused`; a connection lost during the write gives `comm`. Writes are never
retried. Every attempt, allowed or not, is one JSON line in `audit_log` (`time`, `token`, `tag`, `old`,
`value`, `ok`, `error`, `kind`, and `momentary` for buttons; for a refused write, a `tag` or `value` longer than 256
characters is cut to its first 256 and `...`), written by a background thread that keeps the
file open: rotate it by copying and truncating it, or move it and restart the server. A line that cannot be
written is lost and counted in `/stats` `audit_errors`.

## Momentary buttons

`{"op":"momentary","id":N,"tag":"Bench.StartPB","action":"press"|"hold"|"release"}`, for BOOL tags and bits
(not bits of a word on S7comm-plus: they can't be written),
with the same checks as a write. `press` writes true and `release` false, each acked like a write. While the
button is held the client sends `hold` every 300 ms (no ack). With no `press` or `hold` for
`momentary_timeout_ms`, the server writes false itself (`/stats` `momentary_timeouts`), and a closed
connection releases everything it held, also when the server shuts down. A release that fails because the
PLC is not reachable is written again when the PLC connects, and one refused while it stays connected (a
tag table reload, a busy controller) is written again every half second until it goes through. So a lost tab, a crashed browser or a cut cable
never leaves a jog button pressed.

## Tag info

The first time a connection subscribes a name, the server sends its info before the values:

```json
{"op":"info","d":{"Bench.SpeedSP":{"type":"REAL","writable":true,"rate_ms":250,"group":null,
 "min":0,"max":1800,"units":"rpm","description":"Spindle speed setpoint"}}}
```

`type` comes from the controller (null until the PLC is connected), `writable` is true only when the settings
say so and this connection's token may write it, `dims` is set for a whole array, `bits` on a word with bit
names. Bits and bit names are `BOOL`. Info is sent again after a tag table reload and when a PLC connects.

## Codegen: the typed tag tree

```
ciplink-server types --url http://127.0.0.1:8765 --token T --out src/plc.ts
```

reads `GET /tags` from a running server (real or `--mock`) and writes a TypeScript module: one interface per
UDT, a `PLC1Tags` interface of the controller and `Program:` scopes, and `export const PLC1 = tagTree<PLC1Tags>(...)`.

```ts
import { PLC1 } from "./plc";
<TagValue name={PLC1.Tank[2].Level} />          // "Tank[2].Level"
<NumericInput name={PLC1.Bench.SpeedSP} />       // compiles only if its settings make it writable
<TagLamp name={PLC1.Bench.StatusWord.EStop} />   // bit names from the settings; .bit(3) for any bit
```

Leaves are `TagRef<number|boolean|string, W>`, with `W` true where the settings make the path writable (the
server's own resolution of decorators and rules, from `/tags`), so
`useWriteTag`, `NumericInput` and `MomentaryButton` reject read-only tags at compile time. Arrays are
`TagArray<T, N>` with a literal `length`, not refs: a bare array name reads and writes only its first
element, so use `Trend[0]`. On an S7 PLC (`s7plus`, `s7`) BYTE, WORD, DWORD and LWORD are numbers with `.bit(n)`
(not lists of bools), dates, times of day and DTL are strings, TIME / S5TIME / LTIME numbers, and an array indexes
from its declared lower bound (`Reals[1]` for an `Array[1..3]`; the tagTree meta lists those bounds as `lower`). A
data block's type, which the PLC names by number, is named after the data block (`S7P_DB_TestDB`). The header gives the tag table version: run it again after a
download and let `tsc` show what changed. With one `--plc` (or none) names are unqualified; with several,
one tree per PLC with qualified names. `--format names` writes the 0.2 union `type TagName = "..." | ...`.

## Protocol (v1)

JSON messages over `ws://host:port/ws` (`wss://` with TLS). Every 0.3 addition is optional, so 0.2 clients keep working.

| op | dir | fields |
|---|---|---|
| `hello` | c→s | `v: 1`, `token`; must be first |
| `welcome` | s→c | `v`, `plcs: {PLC: state}`, `write` (the token has write patterns), `features: ["info","momentary","readback","errors"]` |
| `sub` | c→s | `id`, `tags: [...]`, `tier` (1-3, default 1), `page`; with `page` and no `tags`: that page's learned tags. Reusing an id replaces it |
| `unsub` | c→s | `id` |
| `info` | s→c | `d: {name: info}` (see Tag info) |
| `values` | s→c | `d: {name: [value, quality, t, error]}`: changes only; after a `sub`, the cached values |
| `write` | c→s | `id`, `tag`, `value` |
| `momentary` | c→s | `id`, `tag`, `action: press / hold / release` |
| `ack` | s→c | `id`, `ok`, `error`; for write and momentary also `kind` and `value` (the read-back) |
| `status` | s→c | `plcs: {PLC: "connecting" / "connected" / "disconnected"}` |
| `meta` | s→c | `plc`: its tag table was reloaded (online edit, download): fetch `/tags` again |
| `error` | s→c | `id`, `error`: a bad request (`id` null when unknown) |

- A bad token, a first message that is not `hello`, or another protocol version: closed with code **4401**.
  See Limits for the other ways the server closes a connection.
- `quality`: `good`; `missing` (no such tag, or not readable from outside: value null); `bad` (the read
  failed: the **last value is kept**); `stale` (PLC disconnected: last value kept). `error` is null when good,
  else `{"kind": "...", "message": "..."}` with ciplink's kinds (`not_found`, `access`, `comm`, ...).
- Values: structs are objects, arrays lists, bytes hex strings, NaN and infinities the strings `"NaN"`,
  `"Infinity"`, `"-Infinity"`. `t` is ms since the epoch. A numeric change below the tag's `deadband` is not sent.
- Writes and reconnects: see Writes. Reconnects back off 1, 2, 5, then every 10 s.

The conformance suite of ciplink-tagserver (`tests/conformance/`) checks a server against this table over a real
WebSocket: `pytest tests/conformance --url http://host:8765 --token T --viewer-token V` against
`ciplink-server run --config examples/bench/tagserver.toml --mock`.

## Tiers and pages

A poll costs about 12 ms per packet plus 1.35 ms per read, so the server reads only what is on screen
every cycle:

| tier | read |
|---|---|
| 1 | every cycle (or its poll group's rate): what is on screen |
| 2 | round robin, each tag about every `tier2_period_s`: what is likely next |
| 3 | never: accepted and kept, not polled |

A tag's tier is the lowest among its subscriptions. A tag new at tier 2 is read at the next tick, then in its
slice. When its last tier-1 subscription ends it is read at tier 2 for `grace_s` more, so going back to a page
finds fresh values, then it drops out (or to tier 3).

**Pages.** A tier-1 `sub` carrying `"page": "/line1"` (the client's current route) teaches the server that
page's tags; it keeps the union per page in `pages_file` (saved a moment after a change, by an atomic
rename, and loaded at startup). A `sub` with a `page` and no `tags` subscribes the tags learned for that
page, at its `tier` (2 for a link to it); it is empty until the page has been visited, and follows what the
page learns. Its values are keyed by the plain tag names with one PLC, else by qualified names.

Only names in the PLC's tag table are learned (a bit by its word), so a client cannot make the server poll
and save names the PLC does not have; a page sent while the PLC was never connected learns nothing. The
server learns at most 1000 pages, page paths up to 256 bytes, `max_tags_per_sub` tags per page and 100,000
tags in all; past that, pages learn nothing new.

Known limits: a page's learned list only grows (a tag removed from a page, or deleted from the PLC, stays
listed until you edit or delete `pages_file`), and a tier-1 subscription re-sent after the route changed
(say, a component that stays mounted across pages) teaches the new page its tags too.

**Read planner.** Members of one struct can be read through one read of that struct and sliced out:
for `Line1.Motor.Speed` and `Line1.Motor.Current`, `Line1.Motor` is read once. Two or more elements of a
1-D atomic array (`Trend[3]`, `Trend[4]`, `Trend[7]`) can become one ranged read `Trend[3]{5}`. An extra
packet costs far more than a few reads, so the planner estimates each read's request and reply bytes and
takes groups best first, each only if it adds at most 450 reply bytes per read saved and the cycle's
estimated packet count stays what plain reads would take. A `together` rule forces its struct whole
whatever the cost (if it fits a packet). Never grouped: bit access, element counts, whole arrays, strings,
BOOL arrays, and AOIs that cannot be read whole. If a struct read fails, its members are read one by one
in the same cycle, and the struct is tried whole again after 60 s or a reload (`group_fallbacks`).
`planner = false` turns it off.

## TLS

Plain HTTP and `ws://` are the default. With a certificate the server serves HTTPS and `wss://` on the same
port instead (plain connections are refused):

```toml
[server]
host = "0.0.0.0"
tls_cert = "certs/server.pem"      # PEM certificate chain, the server's certificate first
tls_key = "certs/server-key.pem"   # PEM private key (PKCS#8, PKCS#1 or SEC1)
```

Both are needed, and a file that cannot be read stops the server at startup. Clients then connect to
`wss://host:port/ws` and fetch `https://host:port/tags`; the certificate must be one the browser trusts for that
host name (your CA's, or a public one behind a DNS name). The key file is read at startup only: restart the
server after renewing the certificate. A client gets `hello_timeout_ms` for its TLS handshake too.

## OPC UA

SCADA and MES clients can browse, read, monitor and write the same tags over OPC UA. The OPC UA server is off by
default; an `[opcua]` table turns it on, next to the WebSocket server:

```toml
[opcua]
host = "0.0.0.0"              # default: the [server] host
port = 4840                   # opc.tcp://host:4840/
security = ["Basic256Sha256"] # endpoints: "None" and/or "Basic256Sha256" (Sign and SignAndEncrypt); this is the default
anonymous = false             # anonymous sessions (they read, never write)
pki_dir = "opcua-pki"         # trusted and rejected client certificates
# cert = "opcua/server.der"   # the server certificate (DER) and its key (PEM), together;
# key = "opcua/server.pem"    # default <pki_dir>/own/cert.der and <pki_dir>/private/private.pem
trust_client_certs = false    # true trusts every client certificate (a test bench, not a plant)
```

The endpoints are advertised at `opc.tcp://<host>:<port>/`; with `host = "0.0.0.0"` that is the address
`0.0.0.0`, so a client that takes the URL from the endpoint list must keep the host name it connected to.

**Certificates.** Without a certificate at `cert`, the server makes a self-signed one (application URI
`urn:ciplink-server`) on its first start and keeps it there, next to the config, so clients trust it once. A
client's certificate on a `Basic256Sha256` endpoint must be trusted: a new one lands in `<pki_dir>/rejected`, and
moving it to `<pki_dir>/trusted` lets that client in (or set `trust_client_certs = true`). A certificate or key
that is there but cannot be read stops the server at startup, as a bad TLS certificate does.

**Security.** The RSA code under async-opcua (the `rsa` crate) has a known timing side channel in RSA decryption,
RUSTSEC-2023-0071 (Marvin), with no fixed release yet; it is used in the OPC UA handshake and to decrypt passwords.
Offer only `Basic256Sha256` (SignAndEncrypt) on a plant network, and do not let the OPC UA port face untrusted
networks.

**Users.** A session logs in with a token of the config: the user name is the token's name (`hmi1`), the password
its `secret`. Passwords are encrypted with the server certificate (Basic256Sha256), also on a `None` endpoint. The
token's write patterns apply as for a WebSocket client; an anonymous session (only with `anonymous = true`) writes
nothing, even next to a token named `anonymous`. A wrong secret is refused with `BadUserAccessDenied`.

### Address space

Each PLC is a folder under `Objects`. Its tags are variables in it (program tags in a `Program:X` folder), and
a structure (UDT or AOI) is an object whose members are its children, down to the atomic members; an AOI shows
the members readable from outside, and an array of structures has one object per element (`Arr[2]`). An array
of atomic values is one array variable (`ValueRank` and `ArrayDimensions` set). The folder fills once the PLC has
connected (the tag table comes from the controller) and is rebuilt when the tag table reloads.

Node IDs are strings in the server's namespace `urn:ciplink-server:tags`: `ns=<index>;s=<plc>/<tag>`, the tag's
qualified name, for example `ns=2;s=PLC1/Line1.Motor.Speed` or `ns=2;s=PLC1/Program:Station1.Motor`. Look the
index up by the URI in the server's `NamespaceArray` rather than assuming 2.

| controller type | OPC UA DataType |
|---|---|
| BOOL | Boolean |
| SINT / USINT, BYTE | SByte / Byte |
| INT / UINT, WORD | Int16 / UInt16 |
| DINT / UDINT, DWORD | Int32 / UInt32 |
| LINT / ULINT, LWORD | Int64 / UInt64 |
| REAL / LREAL | Float / Double |
| STRING and the string types | String |
| anything else (a type the server cannot map) | BaseDataType, the value's own type |

BYTE, WORD, DWORD and LWORD are unsigned integers over OPC UA (bit 0 the lowest bit), read and written, not the
lists of bools the WebSocket clients get from a Logix PLC; an array of them is an array of unsigned integers. A structure has no value of its own (`BadAttributeIdInvalid`): read or monitor its members.

### Values and quality

Values come from the same polling as the WebSocket clients get, and only for what OPC UA clients use: a tag is
polled while a client monitors it, or for 10 s after a client read it (a client polling with Read keeps it
polled). A monitored item in the `Disabled` monitoring mode polls nothing. A Read of a tag that is not polled yet
waits up to 5 s for its first value; a Read of a tag the polling has no room for (see OPC UA limits) is
`BadResourceUnavailable` at once. Browsing polls nothing.

| tag state | StatusCode |
|---|---|
| good | `Good` |
| connection lost, last value kept | `UncertainLastUsableValue` (value and source timestamp of the last read) |
| connection lost, no value yet, or the PLC is not connected | `BadNotConnected` |
| first value not read yet | `BadWaitingForInitialData` |
| no room left in the polling (a Read) | `BadResourceUnavailable` |
| the tag is not in the controller | `BadNotFound` |
| the tag is not readable (external access) | `BadNotReadable` |
| a read error (communication / other) | `BadCommunicationError` / `BadDeviceFailure` |
| a value that does not fit the variable's type | `BadTypeMismatch` (no value) |

The source timestamp is the time of the PLC read. To be told of a quality change whose value stays the same
(the connection drops), monitor with a `DataChangeFilter` whose trigger is `StatusValue`: monitored items
without a filter are reported on value changes only.

### Writes

A variable's `AccessLevel` is writable when the tag settings make the tag writable (rules, decorators,
`[plc.P.tags]`); its `UserAccessLevel` also needs the session's token to have a matching write pattern. Writes go
through the same checks as WebSocket writes (min/max, element counts, queued writes) and are audited with the
token's name. A tag that is not an array is written whole. An array is written one element at a time, with an
index range of one index per dimension (`2`, or `1,2` for a two-dimensional array); a range of elements (`0:3`)
is `BadWriteNotSupported`. A whole array is written only on an S7 PLC (`s7plus` or `s7`), whose drivers write a
whole array of numbers (a multi-dimensional one in row-major order) and refuse the arrays they can't write
whole (see [Writes](#writes)); on a Logix PLC it is `BadWriteNotSupported`. OPC UA counts elements from 0 in each dimension; the server
writes the PLC's own element, so on an S7comm-plus `Array[1..3]` index 1 is element 2, and on an
`Array[1..2, 0..2]` index `1,2` is element `[2,2]`. An index past the end is `BadIndexRangeNoData`, a wrong
number of indexes `BadIndexRangeInvalid`. A Read straight after a good write already has the value the write
read back (in its array, for an element).

| write result | StatusCode |
|---|---|
| written | `Good` |
| no matching write pattern, or an anonymous session | `BadUserAccessDenied` |
| not writable by the tag settings, or refused by the controller | `BadNotWritable` |
| outside min/max | `BadOutOfRange` |
| the value does not fit the tag's type | `BadTypeMismatch` |
| too many writes of the token waiting | `BadTooManyOperations` |
| the PLC is not connected / a communication error | `BadNotConnected` / `BadCommunicationError` |

### OPC UA limits

- OPC UA sessions at once: `max_sessions` (counted apart from the WebSockets).
- Monitored items of the server's tag nodes per subscription: `max_tags_per_sub`. The tags polled for all OPC UA
  clients together: `max_subs_per_session` x `max_tags_per_sub`; a monitored item of one more tag is refused with
  `BadTooManyMonitoredItems` (items of a tag already polled are not limited), and served once room is freed.
  Each item over a limit gets that status on its own; the other items of the request are created.
- Publishing intervals from 100 ms. A PublishRequest without a timeout hint waits for the next notification or
  keep-alive, however long the subscription's keep-alive interval.
- Writes waiting for the PLC, per token: `max_writes_per_session`.
- At most 100,000 nodes per PLC and 32 levels of structure nesting; tags past that are left out (and logged).
- No history, events, alarms or methods; writes of other attributes than Value are refused.
- The `sessions` count of `/stats`, `/metrics` and `/status` includes the OPC UA server's own clients of the tag
  service: one that holds the polling, and one per token (and one for anonymous sessions) that wrote over OPC UA.
  The MQTT publisher adds one more.

## MQTT and Sparkplug B

The server can also publish tags to an MQTT broker, as an [Eclipse Sparkplug B](https://sparkplug.eclipse.org/)
3.0 edge node (the default) or as plain JSON. It is off unless the config has an `[mqtt]` table:

```toml
[mqtt]
broker = "mqtt://192.0.2.10:1883"    # mqtts:// for TLS; default ports 1883 and 8883
group_id = "Plant1"                  # Sparkplug group id
edge_node_id = "Line1Server"         # Sparkplug edge node id: this server
tags = ["PLC1/Line1.Speed", "PLC1/Line1.Count", "Line2/Tank.Level"]
# client_id = "Line1Server"          # default: the edge node id
# ca_file = "certs/broker-ca.pem"    # mqtts://: the broker's CA (default: the system's trusted roots)
# username = "ciplink"
# password = "change-me"
# keep_alive_s = 30
# qos = 0                            # JSON mode only: 1 publishes the values at QoS 1
# write_token = "scada"              # turns DCMD writes on, with this token's write patterns
# mode = "sparkplug"                 # or "json" (see below)
```

`tags` are named as clients name them (qualified, or unqualified with one PLC) and are read at tier 1 all the time,
like a screen that never closes, at their poll group's rate; at most `max_tags_per_sub` of them, or the server does
not start. A broker that cannot be reached does not stop the
server: it tries again every 2 seconds and logs why it failed. `group_id` and `edge_node_id` must not contain `/`,
`+` or `#`, nor `topic_prefix` `+` or `#`. The broker is a host name or an IPv4 address (an IPv6 literal such as
`[::1]` is not supported; give the broker a host name).

**Topics.** The server is the edge node `<group_id>/<edge_node_id>`; each PLC with tags in the list is a device
named as the PLC.

| Message | Topic | When |
|---|---|---|
| NBIRTH | `spBv1.0/<group>/NBIRTH/<node>` | connected to the broker; a rebirth request |
| DBIRTH | `spBv1.0/<group>/DBIRTH/<node>/<plc>` | the PLC's first values after it connects (or after the NBIRTH, for a PLC already up); again when a tag's type changes (a download) |
| DDATA | `spBv1.0/<group>/DDATA/<node>/<plc>` | the tags whose value changed (report by exception: each poll, with the tag's `deadband`) |
| DDEATH | `spBv1.0/<group>/DDEATH/<node>/<plc>` | the PLC disconnects |
| NDEATH | `spBv1.0/<group>/NDEATH/<node>` | the MQTT will: the broker publishes it when the server dies or its network drops; also published on a clean stop |
| NCMD | `spBv1.0/<group>/NCMD/<node>` (subscribed) | `Node Control/Rebirth` = true: NBIRTH and every DBIRTH again |
| DCMD | `spBv1.0/<group>/DCMD/<node>/+` (subscribed only with `write_token`) | writes, see below |

Births, DDATA and DDEATH use QoS 0 (as Sparkplug B requires; `qos = 1` is refused in this mode) and the NDEATH
QoS 1; nothing is retained. While the
broker is away nothing is queued: the reconnect publishes a new NBIRTH and DBIRTHs with the current values. A
message that does not fit in the client's send queue (a slow broker) is dropped with a warning; the gap in `seq`
tells the host to ask for a rebirth.

**Metrics.** A metric is named as the tag in `tags` without its PLC (`Line1.Speed`, `Program:Main.Count`), with an
alias numbered from 1 in `tags` order (unique in the node). DBIRTH carries every metric of the PLC with its name,
alias, data type, value and the time it was read; DDATA carries only the changed metrics, by alias, with their
read time. A tag that is missing or whose read fails is published with `is_null` set; a value that only went
stale (the PLC is disconnecting) is left to the DDEATH. When a PLC connects again its DBIRTH has only what was read
since: a tag of a slower poll group is `is_null` (stamped with the birth's time) until its first read, sent as
DDATA.

| PLC type | Sparkplug data type |
|---|---|
| BOOL, a bit (`Word.3`) | Boolean (11) |
| SINT, INT, DINT, LINT | Int8 (1), Int16 (2), Int32 (3), Int64 (4) |
| USINT, UINT, UDINT, ULINT | UInt8 (5), UInt16 (6), UInt32 (7), UInt64 (8) |
| BYTE, WORD, DWORD, LWORD of an S7 PLC (`s7plus`, `s7`: integers) | UInt8 (5), UInt16 (6), UInt32 (7), UInt64 (8) |
| REAL, LREAL | Float (9), Double (10) |
| STRING | String (12) |
| structures, arrays, BYTE/WORD/DWORD/LWORD of a Logix PLC (lists of bools), anything else | String (12) holding the value as JSON text |

Int8 to Int32 values are sent in `int_value` as 32-bit two's complement and Int64 in `long_value`. A tag whose
type is not known at its birth (no such tag) is a String; if its type becomes known later, the PLC's DBIRTH is
sent again.

**Sequence numbers.** NBIRTH carries `bdSeq` (Int64) and `Node Control/Rebirth` (Boolean, false). `bdSeq` is 0
when the server starts and one more on each new connection to the broker (255 wraps to 0); the will registered with
that connection is an NDEATH with the same `bdSeq`, so a host can pair them. `seq` is 0 in NBIRTH and one more in
each DBIRTH, DDATA and DDEATH, wrapping from 255 to 0; NDEATH has none.

**DCMD writes** are off unless `write_token` names a `[token.X]`. Then a DCMD metric (by alias or by name) of a
published tag is written as a WebSocket client with that token would write it: the token's write patterns, the
`writable` rule, `min`/`max`, the limit of queued writes and the audit log (with the token's name) all apply.
Values are taken by the metric's data type; a String metric is taken as it is published (plain text for a string
tag, JSON text for a structure or array). Sparkplug has
no reply to a command: the new value comes back as DDATA, and a refused or failed write is logged and audited.
A command the broker delivers as retained (one left on the topic, replayed at every subscribe) is logged and
ignored, NCMD and DCMD alike: only live commands are acted on.

Not supported: the primary host `STATE` topic, templates, datasets, metric properties and historical values.

**Plain JSON.** With `mode = "json"` each tag is a retained topic `<topic_prefix>/<plc>/<tag>` holding
`{"value": 12.5, "quality": "good", "t": 1767225600000, "error": null}`, published at `qos` whenever the value or
its quality changes (including `stale` when the PLC disconnects). `<topic_prefix>/status` is a retained `online`,
and `offline` (the will, and on a clean stop). On each (re)connect every tag's latest message is published again,
then `online`. A message the MQTT client's queue cannot take (a slow broker) is not lost: the newest one of each
topic is tried again, and `online` waits until none is waiting, so `online` means every retained topic is current.
JSON mode does not take writes.

```toml
[mqtt]
broker = "mqtt://192.0.2.10"
mode = "json"
topic_prefix = "site1"               # default "ciplink"
tags = ["PLC1/Line1.Speed"]
```

## Limits

The server is meant to face a plant network, so one client cannot take it over:

| limit | setting | what happens |
|---|---|---|
| no `hello` in time | `hello_timeout_ms` | closed with **1008** |
| client not heard from (the server pings every third of it; a pong counts) | `idle_timeout_ms` | closed with **1001**, its subscriptions released and buttons let go |
| client does not take a message (it stopped reading) | `send_timeout_ms` | dropped, as above |
| message or frame over 1 MiB | | closed |
| more than 256 messages or 4 MiB waiting for the server, or 1000 replies or 4 MiB of them waiting for the client | | closed with **1008** |
| WebSockets open at once | `max_sessions` | `/ws` answers **503** |
| HTTP connections open at once (a WebSocket stops counting once upgraded) | `max_sessions` + 64 | the next one waits to be accepted |
| request headers (or a TLS handshake) not all sent in time, an idle keep-alive connection included | `hello_timeout_ms` | closed |
| subscriptions per connection, tags per subscription | `max_subs_per_session`, `max_tags_per_sub` | an `error` reply |
| writes waiting for the PLC per connection | `max_writes_per_session` | the ack has kind `busy` |

## HTTP

- `GET /health`: per PLC `state`, `last_cycle_ms`, `last_ok_ts`, `reconnects`, `reloads`. The status is 200
  while every PLC is connected and **503** otherwise (same body), so a load balancer or monitor can use it. It
  needs no token.
- `GET /stats`: the server's counters and each PLC's diagnostics as JSON (see [Diagnostics](#diagnostics)).
- `GET /metrics`: the same counters in the Prometheus text format (see [Metrics](#metrics)).
- `GET /status`: a status page for technicians, in a browser (see [Status page](#status-page)).
- **The stats token.** With `stats_token` set in `[server]`, `/stats`, `/metrics` and `/status` need it, as
  `Authorization: Bearer <stats_token>` or as `?token=<stats_token>` in the URL (for a browser), else they answer
  401. Without it they are open. A client token is not the stats token.
- `GET /tags?plc=NAME` with `Authorization: Bearer <secret>`: `{plc, protocol, state, version, tags: [{name,
  type, dims?, lower?, aoi_readable?}], types: {UDT: {members: {m: {type, dims?, lower?}}}}, rules, groups,
  decorators, udt, tag_settings}` (`tag_settings` is the PLC's `[plc.P.tags]` table; `lower` the declared lower
  bound of each dimension of an S7 array, when one is not 0). Strings (WSTRING too) show as type `STRING`. `plc` may be left out with one PLC. CORS allows GET from any origin (the TagBrowser fetches it).

## Diagnostics

`GET /stats` gives the server's counters: `version`, `uptime_s`, `now_ms` (the server's clock, ms since 1970), `sessions` (clients of the tag service: WebSocket clients past `hello`, and the OPC UA server's and the MQTT publisher's own),
`writes`, `write_rejects`, `momentary_timeouts`, `audit_errors`, and `mqtt`: the [MQTT publisher](#mqtt-and-sparkplug-b)'s
broker link, null without `[mqtt]` (`connected`, `connects`, `disconnects`, `publish_errors` for messages not sent,
`last_error` for why the link last failed or could not be made). Per PLC:

| key | meaning |
|---|---|
| `state`, `state_s` | `connecting`, `connected` or `disconnected`, and the seconds since the PLC last connected or lost its connection (how long it has been up, or down: retries do not restart it) |
| `reconnects`, `reloads` | reconnect attempts, tag table reloads |
| `last_error`, `last_error_ts` | the last connection error (an open that failed, or the error that lost the link) and its time in ms since the epoch; kept after a reconnect |
| `cycles`, `last_cycle_ms`, `avg_cycle_ms`, `max_cycle_ms` | poll cycles run, and the last, mean and longest cycle time |
| `cycle_ms`, `overruns` | the configured poll period, and cycles that took longer than their period |
| `reads_per_cycle`, `tags_per_cycle`, `tags_polled` | read services and tags of the last cycle, tags read in total |
| `read_errors`, `tag_errors` | tag reads that failed (quality `bad`; missing tags are not counted), and per tag `{count, error}` for the first 50 tags that failed |
| `missing`, `missing_tags` | subscribed tags the PLC does not have or will not let be read, and the first 100 of their names |
| `writes_ok`, `writes_failed` | writes that went through, and writes that failed (refused while disconnected, rejected by the PLC, lost with the link). Writes the server's checks rejected are `write_rejects` |
| `subscriptions`, `tier1`, `tier2`, `tier3`, `group_fallbacks`, `groups` | see [Tiers and pages](#tiers-and-pages) and [Poll groups](#poll-groups) |
| `session` | the driver's own connection counters, as `stats()` gives them ([Connection diagnostics](diagnostics.md)); null in mock mode |

The server makes a new driver for each connection, so `session` counts the current connection only (the last one
while disconnected); the other counters run from the server's start.

### Metrics

`GET /metrics` serves the counters in the Prometheus text exposition format (version 0.0.4), for Prometheus, Grafana
Agent, Telegraf and the like. Each PLC's series carry a `plc` label with its name in the config, never its address:

```text
ciplink_plc_connected{plc="PLC1"} 1
ciplink_plc_poll_cycles_total{plc="PLC1"} 18204
ciplink_plc_cycle_avg_seconds{plc="PLC1"} 0.0123
ciplink_plc_writes_total{plc="PLC1",result="failed"} 2
ciplink_plc_tag_read_errors_total{plc="PLC1",tag="Line1.Motor.Speed"} 4
```

| metric | type |
|---|---|
| `ciplink_server_info{version}` (always 1), `ciplink_server_uptime_seconds`, `ciplink_server_clients` | gauge |
| `ciplink_server_writes_total`, `_write_rejects_total`, `_momentary_timeouts_total`, `_audit_errors_total` | counter |
| `ciplink_mqtt_connected` (1 or 0; with `[mqtt]` only) | gauge |
| `ciplink_mqtt_connects_total`, `_disconnects_total`, `_publish_errors_total` (with `[mqtt]` only) | counter |
| `ciplink_plc_connected` (1 or 0), `ciplink_plc_state_seconds`, `ciplink_plc_subscriptions`, `ciplink_plc_missing_tags` | gauge |
| `ciplink_plc_cycle_last_seconds`, `_cycle_avg_seconds`, `_cycle_max_seconds` (none before the first cycle) | gauge |
| `ciplink_plc_reconnects_total`, `_reloads_total`, `_poll_cycles_total`, `_cycle_overruns_total`, `_tags_polled_total`, `_read_errors_total`, `_group_fallbacks_total` | counter |
| `ciplink_plc_writes_total{result}` (`ok`, `failed`), `ciplink_plc_tag_read_errors_total{tag}` (the first 50 tags that failed) | counter |
| `ciplink_session_requests_total`, `_replies_total`, `_errors_total`, `_timeouts_total`, `_rejected_total`, `_bytes_sent_total`, `_bytes_received_total`, `_crc_errors_total`, `_bad_frames_total` | counter |
| `ciplink_session_rtt_last_seconds`, `_rtt_avg_seconds`, `_rtt_max_seconds`, `ciplink_session_queue_depth` | gauge |

The `ciplink_session_*` series are the driver's [connection diagnostics](diagnostics.md) of the current connection,
so they start over at each reconnect (Prometheus' `rate()` and `increase()` handle that); mock PLCs have none. With
a stats token, give it to the scraper as a bearer token:

```yaml
scrape_configs:
  - job_name: tagserver
    authorization: { credentials: change-me-3 }
    static_configs: [{ targets: ["192.0.2.5:8765"] }]
```

### Status page

`http://host:8765/status` (add `?token=<stats_token>` when one is set) is a page for technicians: one card per PLC
with its connection state and how long it has been up or down, the last connection error and when it happened, reconnects, cycle time
(last, mean, longest), poll cycles, tags read, read errors, writes, the driver's round trip and requests, the
missing tags and the tags with read errors (each list scrolls in a box of its own), and above them the server's
version, uptime, clients connected, how many PLCs are connected and the MQTT broker link (`connected`, `offline` and
why, or `not used`). It refreshes itself from `/stats` every 2
seconds; the line under the header says when it last did, or that the server cannot be reached. Every value has a
fixed place, so nothing moves while it refreshes. The page is one file served by the server, with nothing loaded
from elsewhere, so it works on a plant network without internet access.

## Mock mode

`--mock` replaces every PLC driver with a simulation of the tags in that PLC's `mock_tags` file, either the
0.2 flat `{"Line1.Speed": "REAL"}` or structured:

```json
{"types": {"TankData": {"Level": "REAL", "Temp": "REAL", "Valve": "BOOL"}},
 "tags":  {"Tank": "TankData[4]", "Trend": "REAL[16]", "Bench": "BenchData", "Program:Bench.Mode": "DINT"}}
```

Types are `NAME` or `NAME[n]`. Reads support members, elements, ranges, bits and whole structs, so the planner
runs as on a PLC. Values are shaped by the name: `temp` 20-90, `level` 0-100, `position` ramps, `count`
counts, words carry a few toggling bits, `speed` follows its `SpeedSP` while a sibling `Running` is true,
`StartPB`/`StopPB` set `Running`, and written values hold. Writes are type-checked like ciplink's. Unknown
names are `missing`. `dump-tags` writes a flat file from a real PLC's tag list; for an `s7plus` PLC it writes
the structured form, each data block a type of its members (named `DB_<name>`). The mock is Logix-like: it indexes
arrays from 0 (a multi-dimensional array becomes one dimension of all its elements) and serves BYTE to LWORD as
lists of bools.
