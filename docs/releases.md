# Release History

## ciplink 0.4.3

- Node.js: the first release on npm, as `@ciplink/node` (npm does not accept the name `ciplink`): `npm install
  @ciplink/node`, `import { LogixDriver } from '@ciplink/node'`. The Node-RED nodes, `node-red-contrib-ciplink`, are on
  npm too.
- :bug: Logix: `read_planned` with `together` could take a structure's members from a read split over several replies,
  if the same tags had been read before without `together`. The plan kept for them was used again.

## ciplink 0.4.2

- Packaging only: nothing changed since 0.4.1.

## ciplink 0.4.1

- :sparkles: S7comm-plus: a STRUCT declared inline in a UDT or data block (not as a UDT of its own) has a type name
  from where it is, `MyUdt_Inner_Struct` (`MyUdt_Inner_Deep_Struct` for one inside it, `MyDB_Loose_Struct` in a
  data block), and a data block's own type has the block's name, instead of type IDs such as `0x91010002`. This
  shows in `data_types`, member types and a result's type. (#3)
- :bug: S7comm-plus: a member of a struct the driver cannot decode reads as its raw bytes and the struct's other
  members still decode; before, the whole struct read as raw bytes. (#3)
- :bug: S7comm-plus: an array of UDTs in a data block without optimized access reads whole and by element; before,
  the PLC dropped the connection for many UDTs (error 10054). The array is one byte-range read, so it is about as fast
  as in an optimized block. Tested on PLCSIM Advanced V8 (S7-1200 G2 and S7-1500). (#3)
- :sparkles: S7comm-plus: a whole structure or UDT, or one element of an array of them (`Line1.Axes[2]`), can be
  written with a dict of every member, and so can one element of an array of DTL. They were refused. Tested on
  PLCSIM Advanced V8, not yet on a real CPU. (#3)
- Tag server: `dump-tags` names a data block's type after the block (`Line1`), as the driver now does, not
  `DB_Line1`.
- :bug: Logix: a structure type with no stored members and size 0, as an array element or a member, let one read
  reply decode into billions of values until memory ran out. A structure value now takes at least one byte; a
  zero-size one is an error. Only a misbehaving device sends such a template. (#4)
- :bug: Logix: a STRING or whole-structure write allocated the structure size the controller sent, up to 4 GiB. A
  structure makeup over 16 MiB (no Logix tag comes near it) now fails to parse, and a write of a larger type (from
  a tag cache file, say) is refused before anything is allocated. (#5)
- :bug: Logix trends: a panic in the worker left `running()` true with no `error()`, and the trend in the
  controller. It is now the trend's error (an internal comm error), and the cleanup still runs. Upload replies whose
  ticks keep going back far enough to overflow the clock are an error, not a wrong `elapsed_us` (or a panic in a
  debug build). (#6)
- :bug: Logix trends: `trend()` with a `duration` too long for the clock (`Duration::MAX`) panicked after the trend
  started in the controller, leaving it there. Such a duration now means no deadline. (#7)
- :sparkles: Logix: `read_planned(*tags, together=[...])` reads a structure once instead of several of its members (or a
  range instead of several elements) when that is cheaper at the connection's size; `together` names structures whose
  members must come from one reply, else they get an error. In every binding. It is the tag server's read planner, now
  in the core. See [Planned reads](reading-writing.md#planned-reads).
- :bug: Tag server: `LEN` or `DATA` of a string inside a structure made the read planner read the structure for
  nothing, then its members one by one.

## ciplink 0.4.0

- :boom: Upgrading from 0.3.7: most of this release is new (classic S7 and OPC UA drivers, MQTT and Sparkplug in
  the tag server, Go, Java, Node.js and Node-RED). What can change for code that ran on 0.3.7: C, C++ and C#
  refuse an option key the driver does not take instead of ignoring it; Rust code needs
  `use ciplink::prelude::*;`; and the other entries marked :boom: below.

- :bug: S7comm-plus: a whole struct or UDT holding an array (`ARRAY[1..3] OF REAL`, of BOOL, STRING, WSTRING or
  CHAR, multi-dimensional, or a multi-dimensional array of structs) read as raw bytes instead of its members. Such
  arrays now decode, flat (last index fastest) as a whole-array read returns them. (#3)
- :sparkles: S7comm-plus: elements of multi-dimensional arrays (`Line1.Grid[1,2]`) read and write; they were
  refused. A whole multi-dimensional BOOL array reads as its elements (it was bytes from a standard block, and from
  an optimized block a list that included each row's padding). Checked on PLCSIM Advanced V7 (CPU 1516, V3.1) in
  optimized and standard blocks; not yet on a real CPU. (#3)
- :bug: S7comm-plus: after a program download, an array element (`Line1.Items[3]`, `Grid[2,1]`) or a whole
  structure could be read from, or written to, another variable (even in another data block) without an error until
  `refresh_tags()`: they were sent without a symbol CRC. An element now carries its array's CRC, which the PLC
  checks, and a whole structure's reply is checked against its type and the type's interface version. A stale
  address is refused, browsed once and sent again; writes too (a write refused because the program changed used to
  fail once). A CPU that refuses a check right after a browse gets that address unchecked, with a warning. Checked
  across two downloads on PLCSIM Advanced V7 (CPU 1516, V3.1). See
  [Tag list and CPU information](s7plus.md#tag-list-and-cpu-information).
- :bug: S7comm-plus: a request the PLC refused whole (a negative return value without item errors) dropped the
  connection. Each of its tags now gets the error, and the connection stays.
- :bug: S7comm-plus: a whole STRING, WSTRING or DATE_AND_TIME array (`ARRAY[0..1] OF STRING[10]`) read as raw bytes
  typed `USInt[]` / `UInt[]`. It now reads as a list of strings typed `STRING[2]`, in optimized and standard blocks.
- :bug: S7comm-plus: `tag_list()` listed a multi-dimensional array of structures once; it now lists its elements'
  members. Such an array a CPU refuses to send whole (item error -47) is read element by element.
- :bug: S7comm-plus: `close()` on a PLC that stopped answering waited the whole socket timeout (forever with none);
  it now waits 2 s at most.
- :bug: S7 (both drivers): a REAL write of a finite number beyond the REAL range (`1e39`) was stored as infinity; it
  is now that tag's `bad_value`. NaN and infinity are still written.
- :bug: S7 (both drivers): DTL and LDT writes past 2262-04-11T23:47:16.854775807 were accepted; they are now
  `bad_value`. DATE takes 1990-01-01 to 2169-06-06 in both drivers (classic stopped at 2168-12-31).
- :bug: S7 (both drivers): a DTL, DATE_AND_TIME, TIME_OF_DAY, LTOD or LDT the CPU holds that is not valid (a DTL of
  month 13, an all-zero DT) read as a plausible but wrong date. It is now that tag's `bad_value`, e.g.
  `invalid DTL from the PLC: month 13`.
- :bug: Classic S7: with a wrong slot or TSAP an S7-1500 resets the TCP connection, and `open()` raised `CommError`
  10054. It now returns False and logs the TSAP, rack and slot.
- :bug: Classic S7: `{1}` read and wrote a scalar. An explicit count now always gives a list (`DB1.DBW0:INT{1}`
  reads `[5]`, type `INT[1]`).
- :bug: Classic S7: the keep-alive (Read SZL) keeps the link on any reply to it, so a LOGO! or S7-200 that answers
  SZL with an error is not reconnected every idle period.
- :bug: Python: a write value no tag can take (`None`) is now that tag's `bad_value`, and the other tags of the call
  are still written; the whole call used to raise `TypeError`.
- :bug: Python: `S7Driver` refuses out-of-range arguments (`pdu_size` outside 64 to 65535, a TSAP, rack, slot or
  connection type out of range) and `socket_timeout=None` with `ValueError` when it is built. `max_queue` below 1
  (which made every request fail with "request queue full") and a negative or NaN `subscribe(deadband=...)` are
  refused with `ValueError` by every driver.
- :sparkles: Python logging: S7comm-plus, S7, Modbus, OPC UA and session records use loggers under `ciplink`
  (`ciplink.s7plus`, `ciplink.s7`, `ciplink.session`, ...); the TLS library's records go to `ciplink.tls` and other
  libraries' to `ciplink.deps`, both at warnings only unless turned on. See [Logging](logging.md).
- :bug: Node.js, Node-RED: a write result gives the value back in the form it was written, so a number written comes
  back a number, not a BigInt, and a Node-RED write message goes through `JSON.stringify` again. A `Date` writes to
  S7 date and time tags as its UTC time in ISO form.
- :bug: C#: writes take `BigInteger`, and `DateTime`, `DateTimeOffset`, `DateOnly`, `TimeOnly` and `TimeSpan` as the
  ISO strings of the S7 date and time types, instead of throwing for the whole call.
- :bug: C ABI, C++, C#, Go, Java, Node.js, Node-RED: an option key the driver does not take is refused with an error
  naming it, so a misspelt `tls_fingerprint` no longer opens without the pin. `max_queue` 0 and an S7 `pdu_size`
  below 64 are refused when the driver is made.
- :bug: C ABI, C#, Java, Go: writing an integer too big for 64 bits names the integer in its error instead of
  `1e+20`. C++: `Value('q')` is a one-character string. Go: `S7PlusDriver.TagList` and `TagInfo` give integers as
  int64.
- :bug: Tag server, S7: bits of words (`Word.3`, rule `bits` names, `X.n` subscriptions) are read on both S7 drivers
  and written on classic S7 as the CPU's own bit. On S7comm-plus a bit write (and momentary on it) is refused with
  `bad_request`: the PLC has no bit access to a word.
- :bug: Tag server, codegen: on S7 PLCs BYTE/WORD/DWORD/LWORD are numbers, dates and DTL are strings, and arrays
  keep their declared lower bounds (`/tags` gives `lower`); data block types get readable names.
- :bug: Tag server: `dump-tags` of an S7comm-plus PLC writes a file `--mock` loads (it looped on
  `bad type "0x92000001"`).
- :bug: Tag server, S7: classic S7 tag names ignore case, an element past an array's end is `missing` with an
  "index out of range" message, and write errors name the tag. A TIA-quoted S7comm-plus name (`"Line1".Count`) gets
  the rules, writability and token patterns of its plain name. A data block's own name is `missing` and is neither
  polled nor learned by pages.
- :bug: Tag server: an array element takes its array's rule settings, so a writable array has writable elements
  (OPC UA AccessLevel included).
- :sparkles: Tag server, S7: a list can be written to a whole array (WebSocket, MQTT, OPC UA).
- :sparkles: Tag server, S7comm-plus: a name the PLC does not have makes the driver browse again (at most once a
  minute), so members added by a download are served without a restart.
- :bug: Tag server: an `s7plus` / `s7` PLC with a bad `path` or `tls_fingerprint`, or a key of another driver
  (`tag_cache_file`, `map_file`, `[plc.X.s7]`, ...), stops the start with a message instead of retrying forever or
  ignoring the key.
- :bug: Tag server, Sparkplug B: S7 BYTE/WORD/DWORD/LWORD are UInt8 to UInt64 metrics, not String. REAL/LREAL
  writes accept the `"NaN"`, `"Infinity"` and `"-Infinity"` that reads send.
- :bug: Tag server, OPC UA: a Read right after a write returns the new value (an element write updates its array at
  once); an element of a multi-dimensional array is writable with one index per dimension (`1,2`); a Read the
  polling has no room for answers `BadResourceUnavailable` at once instead of after 5 s; CreateMonitoredItems over
  the limit fails only the extra items; keep-alives are no longer late (asyncua recreated its subscriptions about
  every 70 s), and a PublishRequest without a timeout hint no longer times out after 30 s.
- :white_check_mark: Tests: both S7 drivers read through a proxy that hands replies over one to three bytes at a
  time, and several frames in one piece.
- :memo: Docs: S7comm-plus needs S7-1500 firmware 2.9 or S7-1200 firmware 4.5 or later; the bindings overview, the
  .NET package and `docs/values.md` cover the Siemens drivers; the Go S7comm-plus example checks its errors.
- :bug: Tag server: a classic S7 or Modbus `keep_alive` (or Modbus `socket_timeout`) too long for a duration
  (`1e300`) panicked the PLC's worker. The `[plc.X.s7]` and `[plc.X.modbus]` tables are now checked as the config
  loads, so such a value (or an unknown key) stops the start with a message.
- :bug: Tag server, MQTT JSON mode: a tag message the client's full queue refused (a slow broker, the replay after a
  reconnect) was dropped, leaving the old retained value while `status` said `online`. The newest refused message of
  each topic is now tried again, and `online` is published after the values, once none waits.
- :bug: Tag server, OPC UA: a monitored item of a tag past what the polling can hold (`max_subs_per_session` x
  `max_tags_per_sub` for all sessions together) was answered Good and never got a value. It is now refused with
  `BadTooManyMonitoredItems`, and a polling subscribe that fails is sent again at the next change of demand.
- :bug: OPC UA client: a value with an uncertain status (a gateway's `UncertainLastUsableValue` after it lost its
  PLC) was returned as an ordinary good reading. It now keeps the value but carries an error of kind `device` naming
  the status and the source time, in reads and subscriptions alike. See [Values](opcua-client.md#values).
- :bug: Node.js: a subscription refused after `subscribe()` returned (an OPC UA server out of subscriptions) no
  longer throws EventEmitter's unheard `error` and stops the process: it ends with the error (`end`'s argument,
  `sub.error`), and an `error` listener still gets it. The `for await` loop no longer queues every batch while its
  body is busy: each tag keeps its latest result and `dropped` counts the ones replaced. Leaving the loop settles a
  pending step. See [Subscriptions](node.md#subscriptions).
- :bug: Tag server, OPC UA: a write to one element of an array (an index range) wrote the wrong element of an
  S7comm-plus array whose lower bound is not 0 (`Array[1..3]`: index 1 wrote element 1, not 2), and failed on a
  classic S7 array tag (`Counts[1]` was not found). OPC UA indexes now map to the PLC's own element, an index past
  the end is `BadIndexRangeNoData`, and a classic S7 array tag's elements are named `Counts[0]`, `Counts[1]`...
- :construction_worker: CI: the Node-RED suite runs as two jobs (node-red 5 on Node 24, node-red 3 on Node 18) that
  each report, on a simulator built in its own step (`CIPLINK_SIM`), so the build no longer runs out mocha's hook
  timeout.
- :bug: Node.js: a whole `number` beyond `Number.MAX_SAFE_INTEGER` (which may already have lost precision) is no
  longer written to an integer tag: the tag's error says to pass a `bigint`, which is exact. REAL and LREAL tags
  still take it. Modbus integer registers likewise take a float only up to ±(2^53 - 1). See
  [Values](node.md#values-bigint-and-buffer).
- :bug: Tag server, Sparkplug B: an NCMD or DCMD the broker delivers as retained is logged and ignored. A retained
  DCMD was written again at every (re)subscribe when `write_token` was set. See
  [MQTT and Sparkplug B](server.md#mqtt-and-sparkplug-b).
- :warning: OPC UA client: a signed or encrypted connection now verifies the server certificate by default
  (`trust_server_certs` defaults to false in every binding): it must be in `pki_dir/trusted` and valid, and an
  unknown one is refused and left in `pki_dir/rejected` for you to check and move to `trusted/`. Accepting any
  certificate is an explicit, development-only opt-in: `trust_server_certs=True` (Go `TrustServerCerts`, which
  replaces `NoTrustServerCerts`). See [Security and identity](opcua-client.md#security-and-identity).
- :bug: OPC UA client: a write split at the server's `MaxNodesPerWrite` whose later request gets no answer (a lost
  connection, the timeout) returns the statuses the server already confirmed, marks the writes of the request in
  flight "the write may have been applied" and the rest "not sent", instead of failing the whole call. See
  [Limits](opcua-client.md#limits).
- :bug: S7: a write whose first request is sent but gets no reply reports its items as "the write may have been
  applied" and the rest "not sent", instead of failing the whole call as if nothing had been sent. See
  [S7](s7.md).
- :bug: Node-RED: a subscribe node whose subscription the PLC refuses after the call returned (an OPC UA server
  out of subscriptions) reports the error on the node, instead of an uncaught exception that stopped Node-RED. See
  [ciplink subscribe](node-red.md#ciplink-subscribe).
- :bug: Node.js: while the JavaScript thread is busy a subscription no longer queues every batch in memory; each
  tag keeps its latest value and `dropped` counts the replaced changes, as in the other bindings. A running
  `TagServer` keeps the process alive until `stop()`, like the adapter. `scanPort` rejects with the error its
  callback throws, and a refused scan no longer leaves a listener on the abort signal. See
  [Node.js](node.md#subscriptions).
- :bug: Go: a failed call reports its own message when other goroutines fail calls on the same driver at the same
  time, instead of possibly another call's.
- :bug: Java: when the native library cannot be found, `TagServer`, `Adapter` and `Ciplink.setLogListener` report
  JNA's search report instead of an ABI version mismatch.
- :sparkles: Tag server: the MQTT publisher's broker link is in the diagnostics: `mqtt` in `/stats` (connected,
  connects, disconnects, messages not sent, the last error), `ciplink_mqtt_*` in `/metrics`, and a line on
  `/status`. See [Diagnostics](server.md#diagnostics).
- :sparkles: Python: cancelling the task that awaits `read_async` or `write_async` (an `asyncio.wait_for` that
  times out, say) takes the request back if it is still queued, so a write the caller gave up on is never sent
  later; one already sent finishes. See [Sessions](sessions.md).
- :bug: C++: `ciplink::S7` and `ciplink::OpcUa` gain `read_request`, `write_request` (cancellable requests) and
  `subscribe_pull`, which the other session drivers already had.
- :bug: OPC UA client: after a lost connection the driver turns `Connected` as soon as the library has reconnected,
  instead of at the session's own next backoff step (up to `reconnect_max` later), when reads and writes were still
  refused as reconnecting. The library's runtime threads are named after the server (`ciplink-opcua host:port`).
- :bug: Tag server, MQTT: an `[mqtt]` tag list longer than `max_tags_per_sub` stops the start with a message,
  instead of a publisher that never sent a value, and `qos = 1` is refused in Sparkplug mode, where DDATA must go
  out at QoS 0. See [MQTT and Sparkplug B](server.md#mqtt-and-sparkplug-b).
- :bug: Tag server: page learning is capped (1000 pages, paths up to 256 bytes, `max_tags_per_sub` tags per page,
  100,000 in all) and a page subscription gets at most `max_tags_per_sub` tags, so a client can no longer grow
  `pages_file` without end. A momentary release of a button the connection did not press now counts toward
  `max_writes_per_session`, and a refused write's tag and value are cut to 256 characters in the audit log. See
  [Tiers and pages](server.md#tiers-and-pages) and [Writes](server.md#writes).
- :bug: Tag server: the replies waiting for a WebSocket client that does not read are capped at 4 MiB as well as at
  1000 messages, and an error reply quotes at most the first 100 characters of a bad message, so one connection can
  no longer make the server hold about a gigabyte. See [Limits](server.md#limits).
- :bug: Tag server, classic S7 PLCs: OPC UA writes to a BYTE, WORD, DWORD or LWORD tag and reads of an array of
  them failed with `BadTypeMismatch`, and a DWORD array (S7 or S7comm-plus) was shown to clients as a BOOL array.
  Only Logix holds bit strings as lists of BOOLs.
- :bug: Tag server: a client that sent half a request could stop the server from ever stopping (no NDEATH, pressed
  buttons not released, the audit log not flushed). HTTP connections now get `hello_timeout_ms` to send a request's
  headers, at most `max_sessions` + 64 are open at once (TLS handshakes included), and on a stop the requests in
  progress get 5 s to finish. See [Limits](server.md#limits).
- :sparkles: Go binding: the package `github.com/RowanRama/ciplink/bindings/go` (cgo over the C library, Go 1.21+)
  with every driver (Logix, SLC, plain CIP, Modbus TCP and RTU, S7comm-plus, classic S7, OPC UA), the adapter,
  trends and the tag server. `Read` and `Write` take a `context.Context` (a cancelled context takes back a request
  still queued), subscriptions and connection events arrive on channels, failed calls are `*ciplink.Error` values
  and failed tags `*ciplink.TagError` values that match their status and kinds with `errors.Is`. `SetLogHandler`
  shows the log and the hex dump; the ABI version is checked when the package loads. Its versions are the tags
  `bindings/go/vX.Y.Z`. See [Go](go.md).
- :sparkles: Java binding (`io.github.rowanrama:ciplink`, Java 11+), a thin JNA wrapper over the C library: Logix,
  SLC, generic CIP, Modbus TCP / RTU, S7comm-plus, classic S7 and OPC UA drivers, the adapter, trends and the tag
  server; `CompletableFuture` async calls whose `cancel` takes back a queued request, subscriptions on a daemon thread
  delivered to listeners and as a `Flow.Publisher`, connection listeners, `SessionStats`, `maxQueue` /
  `requestDeadline`, the log (and hex dump) through `Ciplink.setLogListener`, the ABI check on load, and a
  `CiplinkException` subclass per status. The jar carries the native library for Windows x64, Linux x64 and arm64,
  and macOS; the release publishes it to Maven Central once the maintainer adds the `maven-central` secrets. The
  release's C library and ciplink-server archives and the NuGet package gain linux-arm64. See [Java](java.md).
- :sparkles: Node-RED: the npm package `node-red-contrib-ciplink`, on the Node.js binding. A `ciplink-plc` config
  node (Logix, SLC, Modbus TCP, S7comm-plus, classic S7 or OPC UA; address and driver options; one shared
  connection, closed on redeploy) and the `ciplink read`, `ciplink write` and `ciplink subscribe` nodes, with
  per-tag errors in `msg.errors` and the connection state as each node's status. See [Node-RED](node-red.md).
- :sparkles: Node.js binding: the npm package `ciplink` (Node 18+, TypeScript types), a napi-rs addon on the Rust core
  (`crates/ciplink-node`). Every driver (`LogixDriver`, `SlcDriver`, `CipDriver`, `ModbusDriver`, `S7PlusDriver`,
  `S7Driver`, `OpcUaDriver`), trends, `TagServer` and `Adapter`; promises for every call that waits (never blocking
  the event loop), `connection` events, subscriptions as `changes` events and async iterators, `AbortSignal` to
  cancel a queued request, `CiplinkError` with `kind` and `commKind`, `stats()`, `maxQueue` / `requestDeadline`, the
  log and hex dump through `setLogCallback`, and an ABI check when the addon loads. 64-bit integers are `bigint`, raw
  bytes `Buffer`. Prebuilt addons for win32-x64-msvc, linux-x64-gnu, linux-arm64-gnu and darwin-arm64 as optional
  packages, which include async-opcua (MPL-2.0) like the other bindings. See [Node.js](node.md).
- :bug: Logix, SLC and `CIPDriver`: `socket_timeout` bounds each reply in all, as Modbus already did; a reply that
  trickled in, each piece within the timeout, could wait far longer. Defaults are unchanged, and None still waits
  forever. S7comm-plus keeps its per-read timeout, since a large browse reply streams in for seconds. See
  [Socket timeout](sessions.md#socket-timeout).
- :boom: Rust: the methods the drivers share moved to two traits, written once: `ciplink::Driver` (open, close,
  stop, read, write, their `_async` forms, subscribe, connected, connection state, stats, the connection callback;
  Logix, SLC, Modbus, S7comm-plus, classic S7 and OPC UA) and `ciplink::Cip` (connection size, socket timeout, generic and raw
  messages, module identity, browsing; `CipDriver`, Logix and SLC). The calls are the same, but existing Rust code
  must add `use ciplink::prelude::*;` to bring them into scope. Python, C, C++ and C# are unchanged.
- :boom: other changes that can break existing code or deployments (each is described in its own entry below):
  Rust `SessionOptions` has new public fields (`max_queue`, `request_deadline`, `hex_dump`), so a full struct
  literal needs `..SessionOptions::default()`; Rust `packets::Reply::parse` and `parse_multi_service_reply` take
  `impl Into<Cow<[u8]>>` (pass `&x[..]` for another byte container); Rust `packets::CONNECTION_MANAGER` is a `u16`;
  the `ciplink_server::hub` module is gone (use `tagservice` and `ws`); `ciplink-server` refuses a config with an
  unknown key or an empty token secret (remove the key, set a secret); `GET /health` answers 503 while any PLC is
  down (point a check that wants 200 at `/stats`); S7comm-plus `data_types` keys are TIA names instead of type IDs
  such as `0x91000005`, and a whole FB instance reads as a dict of its members.
- :sparkles: C: `ciplink_abi_version()` and `#define CIPLINK_ABI_VERSION` (now 1) in `ciplink.h`. The number goes up
  by one with every breaking change of the C ABI; additions keep it. The C++ and C# wrappers check it on their first
  constructor and fail with `ciplink.dll ABI N, wrapper expects M` on a mismatch. C++ `ciplink::abi_version()`, C#
  `Library.AbiVersion` and `Library.WrapperAbiVersion`. See [Other languages](api.md#using-the-c-library).
- :loud_sound: C, C++ and C# can see the library's log, the `hex_dump` frames included: C
  `ciplink_set_log_callback(callback, user, level)` (a NULL callback turns it off), C++ `ciplink::set_log_callback`,
  C# `Library.SetLogCallback`. See [Logging](logging.md) and
  [Connection diagnostics](diagnostics.md#traffic-hex-dump).
- :sparkles: pull subscriptions for languages without safe native callbacks (Go, Java through JNA): C
  `ciplink_subscribe` with a NULL callback, then `ciplink_subscription_next(sub, timeout_ms, &json)` returns the next
  batch `{"results": [...], "dropped": n}` or `CIPLINK_STATUS_TIMEOUT`. The buffer keeps one pending result per tag,
  the latest; an older change replaced before it was taken is dropped and counted in the next batch's `dropped`
  (Rust `Changes::dropped`, Python `Subscription.dropped`). Callback subscriptions are unchanged. C++
  `subscribe_pull` and `Subscription::next`, C# `SubscribePull` and `PullSubscription.Next`. See [Other languages](api.md#async-calls-subscriptions-and-connection-events-c-and-c).
- :sparkles: cancel a request still waiting in the driver's queue: it is never sent and completes with a comm error
  of kind `cancelled`; a request already sent finishes normally. C `ciplink_request_cancel` (and the new status
  `CIPLINK_STATUS_CANCELLED`), C++ `read_request` / `write_request` returning a `ciplink::Request` with `cancel()`,
  C# the `CancellationToken` of `ReadAsync` / `WriteAsync` (it used to cancel the task only), Rust
  `Handle::cancel` and `Handle::canceller`. See [Other languages](api.md#async-calls-subscriptions-and-connection-events-c-and-c).
- :sparkles: classic S7comm driver for Siemens S7-300 / S7-400, and S7-1200 / S7-1500 with PUT/GET access enabled
  (ISO-on-TCP, port 102): absolute addresses (`DB1.DBX0.0`, `DB1.DBW2:INT`, `DB1.DBD4:REAL{10}`, `MW10`, `I0.1`,
  `Q1.0`, `DB2.DBB0:STRING[20]`, `T5`, `C3`) over the I, Q, M, DB, timer and counter areas, every elementary type,
  STRING / WSTRING and the date and time types; rack / slot or TSAP options; reads and writes packed into as few
  requests as the negotiated PDU size allows; item return codes as per-tag errors; CPU identity from the SZL. On
  the session core (async, subscriptions, reconnect, keep-alive, stats). Python `S7Driver`, Rust `ciplink::s7`,
  C `ciplink_s7_new` / `ciplink_s7_pdu_size`, C++ `ciplink::S7`, C# `S7Driver`, tag server `protocol = "s7"` with
  `[plc.X.s7.tags]`, and a classic S7 simulator (`"s7"` configs). Tested against the simulator only. See
  [Siemens S7 (classic S7comm)](s7.md).
- :sparkles: an OPC UA client: `OpcUaDriver` reads, writes, browses and subscribes to any OPC UA server over
  `opc.tcp` (security None, Basic256Sha256, Aes128_Sha256_RsaOaep or Aes256_Sha256_RsaPss with Sign or
  SignAndEncrypt; anonymous or username/password; NodeId strings such as `ns=2;s=Line1.Speed` or
  `nsu=urn:example;s=Line1.Speed`). Subscriptions are OPC UA monitored items, and a lost connection reconnects by
  reactivating the session (subscriptions the server lost, after a restart say, are made again). Requests are split
  at the server's MaxNodesPerRead / MaxNodesPerWrite, and the client certificate lives in a per-user PKI directory.
  Python `ciplink.OpcUaDriver`, Rust `ciplink::opcua` (cargo feature `opcua`, built on
  async-opcua), C `ciplink_opcua_new` and `ciplink_opcua_browse`, C++ `ciplink::OpcUa`, C# `OpcUaDriver`. The
  simulator serves an OPC UA server for a config with an `"opcua"` key. See [OPC UA client](opcua-client.md).
- :boom: Rust: the core no longer builds Python objects. `PyObj` and `LogixDriver::tags_py`, `data_types_py`,
  `tag_list_py`, `get_tag_info_py` and `info_py` are gone: the tag model (`TagDef`, `DataType`, `MemberInfo`,
  `TagDefinition`) implements serde, and `WithProbes::new(&defs.tags, &defs.probes)` (with
  `defs = driver.definitions()`) adds the AOI probes. `LogixDriver::info()` returns a typed `ControllerInfo`
  (identity, keyswitch, program name, programs, tasks, modules). Python and C return the same dicts and JSON as
  before.
- :boom: Rust: `Error::Comm` is now a struct variant (`Error::Comm { kind, message }`), `Error::comm` takes the
  kind first, and `TagError` has a new public field `comm` (struct literals need it, or use `TagError::new` /
  `TagError::comm`).
- :boom: C: `ciplink_info`'s `status` is now `{"$bytes": "<hex>"}` like `ciplink_get_plc_info`'s (it was a list of
  the two bytes).
- :sparkles: communication failures say what failed: a `CommKind` (`connect`, `refused`, `dns`, `timeout`, `lost`,
  `not_connected`, `reconnecting`, `closed`, `tls`, `protocol`, `queue_full`, `deadline`, `cancelled`, `internal`,
  `other`) on Python `CommError.comm_kind`, `TagError.comm` and `ConnectionEvent.comm`, Rust `Error::Comm { kind, .. }` and
  `TagError::comm`, the `comm` key of C tag errors and connection events, C++ `TagError::comm` and
  `ConnectionEvent::comm`, C# `Tag.CommKind` and `ConnectionEventArgs.CommKind`. Messages are unchanged. See
  [Errors](errors.md#communication-failure-kinds).
- :recycle: Rust: the public value, result, error, session, option, identity, S7comm-plus and Modbus types implement
  serde, and the C ABI and the tag server's session stats produce their JSON from them (one codec). The C JSON is
  unchanged except that floats are formatted by `serde_json` (`1e100` is now `1e+100`, the same number).
- :sparkles: tag server OPC UA server (off by default; an `[opcua]` table turns it on): SCADA and MES clients
  browse one folder per PLC with its tags as variables (`ns=<urn:ciplink-server:tags>;s=<plc>/<tag>`, structure
  members as children), read, monitor and write them. Tags are polled only while an OPC UA client monitors them
  or read them in the last 10 s, quality maps to `Good` / `UncertainLastUsableValue` / `Bad_*` status codes, and
  writes go through the same tag settings, token write patterns and audit log as WebSocket writes (user name =
  token name, password = its secret; anonymous sessions only read). Security policies `None` and
  `Basic256Sha256`, with a self-signed certificate made on the first start. Built on the async-opcua crates
  (MPL-2.0). See [The tag server](server.md#opc-ua).
- :sparkles: the tag server publishes to MQTT: an optional `[mqtt]` table makes it an Eclipse Sparkplug B edge
  node with a device per PLC (NBIRTH/NDEATH with `bdSeq` and the NDEATH as the MQTT will, DBIRTH with every metric,
  DDATA by exception with `seq` wrapping at 255, DDEATH when a PLC disconnects, rebirth on NCMD
  `Node Control/Rebirth`), or plain JSON (a retained topic per tag). DCMD writes are off unless `write_token` names a
  token, whose write patterns and the usual write checks and audit log then apply. Broker URL `mqtt://` or
  `mqtts://` (TLS with a CA file or the system's roots), client id, credentials, keep-alive and the QoS of data.
  See [The tag server](server.md#mqtt-and-sparkplug-b).
- :sparkles: tag server diagnostics: `GET /metrics` serves the server's and each PLC's counters in the Prometheus
  text format (labelled by PLC name, never the address), and `GET /status` is a self-refreshing status page for
  technicians (connection state and how long it has been up or down, last error, reconnects, cycle times, missing tags, clients,
  version, uptime). `/stats` gains per PLC `state`, `state_s`, `last_error`, `last_error_ts`, `cycles`,
  `avg_cycle_ms`, `max_cycle_ms`, `tags_polled`, `read_errors`, `tag_errors`, `writes_ok`, `writes_failed`,
  `missing`, `missing_tags` and the driver's `session` stats, and `version`, `uptime_s` and `now_ms`. `/metrics` and
  `/status` take the `stats_token` like `/stats`, which now also accepts it as `?token=`.
  See [The tag server](server.md#diagnostics).
- :sparkles: `stats()` and `reset_stats()` on every session driver (Logix, SLC, Modbus, S7comm-plus, classic S7, OPC UA) in every
  binding: requests and replies sent and received, errors, timeouts, rejected requests, reconnects and the last
  reconnect cause, the last error and its time, round trip last / mean / max per request frame, queue depth and the
  age of the oldest queued request, bytes, and Modbus CRC errors and bad frames. Never waits for I/O. Python
  `stats()` (a dict), C `ciplink_stats` (JSON), C++ `ciplink::SessionStats`, C# `SessionStats`.
  See [Connection diagnostics](diagnostics.md).
- :loud_sound: opt-in `hex_dump` session option (off by default): every request and reply frame as hex at debug
  level, naming the endpoint, on the `ciplink::traffic` log target (Python logger `ciplink.traffic`).
- :loud_sound: an S7comm-plus receive that times out now fails with `S7comm-plus receive timed out: ...` (it said
  `S7comm-plus connection broken while receiving: ...`).
- :zap: Logix reads and writes copy less: a received reply buffer is kept without copying it, a read with one waiting caller gets
  its results moved instead of cloned, and a write no longer copies its value to encode it or the whole array into
  every chunk of a write past 65535 elements (a 200,000-element DINT write took about 45% less time against the
  simulator). Rust: `packets::Reply::parse` and `parse_multi_service_reply` now take
  `impl Into<Cow<[u8]>>`, so a `Vec` can be passed by value; a caller passing another byte container (a
  `&Box<[u8]>`, `&mut Vec<u8>`) passes `&x[..]`.
- :recycle: Rust: the CIP and EtherNet/IP codes (encapsulation commands and statuses, packet items, services,
  classes, general and extended statuses) are defined once in the new `ciplink::codes` module, which the drivers,
  the adapter and the simulator share; `ciplink::packets` re-exports its service and status constants from it, and
  `packets::CONNECTION_MANAGER` is now a `u16` like the other class codes. No change on the wire.
  See [CIP reference](cip-reference.md).
- :recycle: Python: the status and identity tables (`ciplink.cip.status_info`: `SERVICE_STATUS`, `EXTEND_CODES`,
  `VENDORS`, `PRODUCT_TYPES`...), the status helpers of `ciplink.packets.util` (`get_service_status`,
  `get_extended_status`, `get_extended_status_code`, `status_kind`), `generic_message` reply parsing and
  `LogixMetadataCredentials.bundled()` now come from the Rust core instead of copies of the reference driver's
  Python code; the names, import paths and values are unchanged. `get_extended_status` of a truncated reply now
  returns None instead of raising, so `generic_message` of an error reply with a truncated extended status now
  returns a Tag whose error is the general status text (it used to raise). See [Python API](api-python.md#lookup-tables-and-low-level-modules).
- :recycle: tag server: the hub is split into a protocol-neutral tag service (subscriptions, writes, momentary
  buttons, page learning, the audit log) and the WebSocket protocol on top of it, so more northbound protocols can
  be added; connection states, qualities and error kinds are enums inside the server, tag paths have one parser.
  No change to the WebSocket protocol, the HTTP endpoints, the limits, the audit log or `pages.json`. Rust: the
  `ciplink_server::hub` module is replaced by `tagservice` (`TagService`, `Sink`) and `ws`.
  See [The tag server](server.md).
- :fire: Python: removed the internal modules `ciplink.socket_` (the Rust core does the transport; nothing used
  it), `ciplink._logix_bundle_codec` and `ciplink._logix_metadata_bundle` (the bundle is sealed into the core).
  They were importable but never documented. `examples/bundle_logix_metadata.py` runs against the reference
  driver only.
- :white_check_mark: [Hardware compatibility](hardware.md): a wiki page of the dated runs on real devices (a
  GuardLogix 5580 at firmware 37.13, frame-identical to the reference driver; an S7-1500 F-CPU at V3.1) and of the
  supported families that have only run against the simulator, generated from `docs/hardware/results.jsonl` (CI
  checks it is in sync). New read-only runners for S7comm-plus, Modbus and SLC/MicroLogix
  (`tools/hw/*_readonly.py`, with `--soak` and `--watch`); they and `tools/hw/readonly_parity.py` write
  `target/hw/<date>_<product>/summary.json` and exit non-zero when a step fails or frames differ, and
  `tools/hw/append_result.py` adds a run to the page.
- :white_check_mark: read-only hardware runners for classic S7 (`tools/hw/s7_readonly.py`: CPU info, PDU size,
  reads) and OPC UA (`tools/hw/opcua_readonly.py`: build info, browse, reads), and `--soak` / `--watch` on the
  Logix runner `readonly_parity.py` too (after its comparison, logging the tag table version, so a download
  during the poll shows). See [Hardware compatibility](hardware.md#adding-a-run).
- :bug: a successful Forward Open reply too short to hold the target connection ID now fails the open with a
  `ResponseError` instead of opening with a truncated ID.
- :bug: a TCP connect that fails keeps the OS error: `Failed to open socket to host:port: <reason>` (refused,
  timed out, no route, name not found) for Modbus and S7comm-plus. Logix and SLC keep the reference driver's
  `failed to open a connection` for `open()`, log the cause at warning level, and give it as the `reconnecting`
  event's error.
- :sparkles: `reconnecting` connection events carry the error that keeps the link down (the loss for attempt 1,
  then the previous attempt's failure, `reconnect refused by the target` for a refusal) in every binding: the
  `error` of Python's `ConnectionEvent`, the C JSON and C++ `ConnectionEvent`, `ConnectionEventArgs.Error` in C#.
  A lost link and failed or refused reconnects are logged at warning level, naming the endpoint.
- :sparkles: optional `max_queue` (a request beyond it fails at once) and `request_deadline` (a request that waited
  longer in the queue fails without being sent) on every session driver, in every binding; both off by default.
  Subscription polls take no place in the queue limit.
  See [Async, subscriptions and reconnect](sessions.md#queue-limit-and-request-deadline).
- :zap: accessors that do no I/O (`tags`, `data_types`, `name`, `info`, `socket_timeout`, `connection_size`,
  `tags_version`, the driver's text) read a snapshot the session updates after every request, so they no longer
  wait behind a reconnect, a browse or a tag upload: Logix (the C, C++ and C# `tags` and `data_types` included),
  SLC, Modbus and S7comm-plus.
- :loud_sound: each session thread is named `ciplink-session <host:port>` and each callback thread
  `ciplink-callbacks <host:port>`, and their log lines name the endpoint.
- :lock: the adapter serves at most 64 TCP sessions at once (`max_sessions`) and closes a TCP session silent for
  120 s (`idle_timeout`) once it has no live class 3 connection, or one that reads no reply that long, in every
  binding; before, every client got a thread and a silent one held it forever.
  See [Adapter](adapter.md#network-notes).
- :bug: `ciplink-server`: a write whose value holds a null inside a list or struct (`[null]`, `{"x": null}`) is
  refused with `bad_value`; it used to write `false`.
- :bug: `ciplink-server` refuses a config with an unknown key in `[server]`, `[plc.X]` or `[token.X]` or an
  unknown top-level table (a typo like `[plcs.X]`), an empty or repeated token secret (an empty one let an empty
  `hello` in), `momentary_timeout_ms = 0` or a negative `grace_s`, naming the key.
- :lock: `ciplink-server` limits what one client can do: a `hello` timeout, pings with an idle timeout (a
  half-open connection is dropped and its subscriptions released), a send timeout for clients that stop reading,
  1 MiB messages, caps on connections (503), subscriptions, tags per subscription and queued writes per
  connection (`busy`), and a connection flooding the server (over 256 messages or 4 MiB waiting) is closed with
  1008.  A page learns only tags the PLC has, and the PLC thread runs at most four queued writes between
  packets, so writes never stop the polling.  See [The tag server](server.md#limits).
- :sparkles: `ciplink-server` serves HTTPS and `wss://` when `[server]` names a `tls_cert` and `tls_key` (PEM);
  plain HTTP stays the default.  See [The tag server](server.md#tls).
- :sparkles: `ciplink-server`: `GET /health` answers 503 while any PLC is not connected (the body is unchanged),
  and an optional `stats_token` in `[server]` makes `GET /stats` need it as a Bearer token.
- :zap: `ciplink-server` serializes each changed value once for all the connections showing it, and tag settings
  are shared from a cache that forgets one entry at a time instead of clearing itself at 10,000.
- :zap: `ciplink-server` keeps the audit log open instead of opening it for every line (rotate it by copy and
  truncate, or move it and restart the server); lines it cannot write are counted in `/stats` `audit_errors`.
- :bug: a Logix tag name whose index ends in a character of more than one byte, such as `Tag[😀`, no longer
  panics the Rust core: as in Python, the last character (meant to be the `]`) is dropped, so this is a bad index
  (`RequestError`).
- :arrow_up: the Rust crates need Rust 1.88 or newer (`rust-version`), the first release with the let chains they
  use; 1.85 never built them.
- :construction_worker: CI also checks that `tools/reference/ciplink_ref` is still v0.2.0's driver and passes its
  tests, that every fixture, `tables.rs` and `ciplink.h` regenerate unchanged (`tools/fixtures/gen_all.py`,
  cbindgen), the minimum Rust version, the Python suites on macOS and the C++ suite under ASan and UBSan; the
  differential test fails instead of skipping when it cannot start the reference (`CIPLINK_DIFF_REQUIRED=1`). The
  aarch64 manylinux wheel is built and tested on an arm runner.
- :white_check_mark: fuzz targets (`fuzz/`, run for a minute each in CI) for the CIP, S7comm-plus and Modbus
  decoders and for paths and tag names, and property tests of the S7comm-plus and Modbus codecs. Tests that
  counted keep-alives in fixed windows or assumed a request was in flight after a sleep now poll or hold the
  request in the simulator (`S7PlusSimulator::on_request` is new).
- :fire: removed `tox.ini` (unused) and `examples/lgx_gui_test.py`; every example is compile-checked.
- :sparkles: S7comm-plus: a whole array of structures the CPU refuses as too large (item error -47) is read
  element by element and returned whole, and a whole FB instance reads as a dict of its members by name (it
  came back as numbered elements).  See [Siemens S7-1500 and S7-1200](s7plus.md).
- :sparkles: S7comm-plus: PLC data types have their TIA names in `data_types` and type names (if any UDT cannot
  be matched for sure, all keep their type IDs), and a data block's comment is its `description` in `tags`, in every
  binding and in `ciplink-server`.
- :sparkles: S7comm-plus: `tags_version` is in every binding (`tags_version` in Python, `TagsVersion` in C#,
  `tags_version()` in C++, `ciplink_s7plus_tags_version` in C).
- :sparkles: `ciplink-sim` S7comm-plus: `fbs` (FB instances), a `comment` per data block and
  `max_struct_array_bytes`.  See [Simulator](simulator.md).
- :boom: Rust: `S7Tag`, `S7Type`, `S7Symbol`, `CpuInfo` and `S7PlusOptions` are `#[non_exhaustive]`; build options
  with `S7PlusOptions::default().with_init_tags(..)` and the other `with_*` methods (or set the fields).
- :bug: S7comm-plus: the resolved-name cache is capped (at 100,000 names), and a reply naming an item that was not requested is a
  CommError instead of a panic.

## ciplink 0.3.7

- The v0.3.6 tag's release build failed (the aarch64 manylinux wheel), so 0.3.6 was not published; 0.3.7 is
  that release.
- :sparkles: Logix and SLC drivers run on a session: one thread per driver does its I/O and packs the reads that
  callers queue together into one read (a caller alone sends the same bytes as before). New in every binding:
  `read_async` / `write_async` (a `Handle` future in Rust, asyncio in Python, `std::future` in C++, real
  `Task`s in C#, completion callbacks in C), `subscribe` with per-tag quality and deadband, connection events,
  background reconnect (100 ms doubling to 10 s, on by default; requests fail fast while reconnecting, a write is
  never re-sent), and a keep-alive request after 30 s idle plus TCP keep-alive.  See
  [Async, subscriptions and reconnect](sessions.md).
- :sparkles: Modbus: `ModbusDriver` for Modbus TCP, RTU on a serial port and RTU over TCP, on the session core
  (merged reads, async, subscriptions, reconnect), in every binding. Tag names, types and descriptions come from a
  CSV map file; plain addresses such as `hr100:float32` work without one. `ciplink-server` serves Modbus devices
  (`protocol = "modbus"`), and `ciplink-sim` simulates one.  See [Modbus TCP and RTU](modbus.md).
- :sparkles: Siemens S7-1500 / S7-1200 over S7comm-plus with TLS (firmware 2.9 and later) in every binding:
  `S7PlusDriver` browses the symbol table (types, arrays, structures, HMI flags), reads in batches of the PLC's
  item limit, writes, reads CPU information and runs on the same session (async, subscriptions, keep-alive,
  reconnect); the PLC certificate's SHA-256 fingerprint is exposed and can be pinned. `ciplink-server` serves it
  with `protocol = "s7plus"`, and the simulator plays one. Tag comments are not read yet.  See
  [Siemens S7-1500 and S7-1200](s7plus.md).
- :sparkles: the adapter is in every binding: `ciplink.Adapter` in Python, `ciplink_adapter_start` and the other
  `ciplink_adapter_*` functions in C, `ciplink::Adapter` in C++ and `Ciplink.Adapter` in C#, with the Rust core's
  events, connections and stats.  See [Adapter](adapter.md).
- :sparkles: browsing marks ciplink devices: `browse_port` and `scan_port` read the ciplink object of every device
  found at an IP address, so a node has an `app` (name, version, status text, assemblies, connections and a
  `summary` line); `get_app(route)` reads it for one device (`app_at` in Rust, `GetApp` in C#, `ciplink_get_app` in
  C).  `examples/device_browser.py` shows the badge and app line.
- :construction_worker: the wiki is published from main whenever the docs change (a tag cannot deploy to the
  github-pages environment).
- :white_check_mark: the adapter's socket tests no longer flake on Windows: test scanners pick their own T→O
  connection IDs, and port 0 tries random ports, since Windows reserves blocks of UDP ports.

## ciplink 0.3.5

- :sparkles: an opt-in EtherNet/IP adapter role in the Rust core (`ciplink::adapter`): an application that starts
  an `Adapter` answers Forward Open and exchanges class 1 I/O, so a Logix controller can own it in its I/O tree
  like an I/O module.  Nothing listens unless an app starts one.  Bindings follow.  See [Adapter](adapter.md).
- :sparkles: the docs are a MkDocs wiki on GitHub Pages, with Python, Rust, C#, C++ and C examples in every guide.
- :bug: a fragmented template or trend read no longer logs `ERROR ... Insufficient Packet Space` for each piece:
  a generic message reply with general status 0x06 (partial transfer, more to read) logs at debug.  Real failures
  still log at error.

## ciplink 0.3.4

- :sparkles: `ciplink-server`: the tag server on the Rust core, a port of the Python ciplink-tagserver 0.4 with
  the same config files, WebSocket protocol and HTTP API (`@ciplink/react` apps work unchanged).  It comes with
  every binding: the `ciplink-server` command and `ciplink.server.TagServer` in the Python package, the
  `ciplink-server` crate, `ciplink_server_start` in C, `ciplink::Server` in C++ and `Ciplink.TagServer` in C#,
  and an executable per platform on the GitHub release.  See [Tag server](server.md).
- :bug: scalar bit strings are no longer taken for BOOL arrays: a `DWORD` read by name gives its 32 bits (not bit
  0), `Name.n` reads bit n of a `BYTE`, `WORD`, `DWORD` or `LWORD` (a tag, member or array element) and
  writes it with a Read-Modify-Write of `Name` itself.  Only a `DWORD` with dimensions is a BOOL array.
  `ciplink-sim` has `BYTE`, `WORD` and `LWORD` tags and members.
- :bug: `ciplink-sim` lists a BOOL array tag's dimensions in the 32-bit words that hold it, as controllers do (a
  `BOOL[64]` is `[2]`), not in BOOLs.

## ciplink 0.3.3

- :sparkles: device browsing like RSWho: `get_ports()`, `browse_port()`, `iter_port()` and `get_identity()`
  list a device's ports, the modules, nodes or (on an EtherNet/IP port) the devices of its subnet, and the identity at
  any route through them, probing from several connections at once.  Every binding has it: Python and Rust, C++
  (`get_ports`, `browse_port`, `scan_port`), C# (`GetPorts`, `BrowsePort`, `ScanPort`) and C
  (`ciplink_get_ports`, `ciplink_browse_port`, `ciplink_scan_port`).  `examples/device_browser.py` is a tree
  browser built on them.
- :bug: `discover()` broadcasts on every network adapter that is up, not only on the addresses the host name
  resolves to (which can leave out a plant network adapter with a static address), and on all of them at once.
- :sparkles: `ciplink-sim` answers the Port Object and TCP/IP Interface Object (a backplane and an EtherNet/IP
  port); `chassis_size` sets the slots of its backplane, `ip`/`netmask` its port and `network` the devices
  on its network.

## ciplink 0.3.2

- :sparkles: controller-side trends: the controller samples tags at a fixed period (down to 1 ms) into the trend
  object Studio 5000 uses, and the driver uploads the samples in batches on a connection of its own, each with the
  controller's timestamp.  A pen is any atomic tag, member or array element of up to 32 bits (BOOL, SINT, INT, DINT,
  USINT, UINT, UDINT, REAL) or a bit; 64-bit types cannot be trended.  `LogixDriver.trend()` in Python, Rust and
  C++, `LogixDriver.Trend()` in C#, `ciplink_trend_start` in C.
- :sparkles: `ciplink-sim` simulates the trend object.

## ciplink 0.3.1

- :memo: the NuGet package now has a README and links to the project and its repository.

## ciplink 0.3.0

- :sparkles: the driver core is written in Rust (`crates/ciplink`) and the Python package drives it through the
  extension module `ciplink._core`.  The Python API, the requests sent (byte for byte), the results and the error
  messages are those of 0.2.0; reads and writes take a third to a quarter of the client CPU, and opening a connection
  with a large tag list (or from the tag cache file) is four to six times faster.  The GIL is released during network
  I/O.
- :sparkles: the same core is available from C (`ciplink.h`), C++ (header-only `ciplink.hpp`), C# (.NET 8+)
  and Rust, see `bindings/README.md`.
- :sparkles: `ciplink-sim`, a simulated Logix, Micro800 or SLC 500 controller for tests in any language.
- :boom: **[Breaking]** the wheels are platform specific (abi3, one per platform for Python 3.9+), and installing
  from source needs a Rust toolchain.  Driver internals the Python driver had (`_sock`, `send`, `_forward_open`,
  `_read_tag`, `encode_value`...) are gone; code that patched them must use the public API.

## ciplink 0.2.0

### LogixDriver

- :sparkles: every `read`, `write`, `get_tag_description` and `authenticate_metadata` error is a `TagError`,
  a `str` with a `kind` (`ErrorKind`) and the CIP `status` and first extended status word `ext` of a
  controller error.  `Tag.error_kind` is the kind, `None` without an error and `OTHER` for a plain string.
  Kinds: `NOT_FOUND` (no such tag, member, element or bit), `BAD_VALUE` (the write value does not fit the type),
  `BAD_REQUEST` (malformed request), `ACCESS` (privilege, AOI local tag, keyswitch or password), `REFUSED`
  (nothing done, retry later: reload backoff, state conflict, upload/download mode), `TABLE_CHANGED` (the tag table
  changed during the request), `COMM` (request or reply lost or unparseable), `DEVICE` (any other controller
  status) and `OTHER`.  The error messages are unchanged.
- :boom: **[Breaking]** write values are checked strictly, a value that does not fit is rejected for that tag
  (`BAD_VALUE`, nothing is sent for it, the other tags are still written):

  - an array given more values than elements (it was truncated)
  - BOOL values other than `True`/`False` or the ints `0`/`1` (any truthy value set the bit), also for
    BOOL arrays, bit members of structures and bits of integers
  - `True`/`False` for an integer, `REAL` or `LREAL`
  - a structure dict with keys that are not members (they were ignored)

  The BOOL and number checks are in the data types, so `SLCDriver` word writes reject `True`/`False` too
  (`write('N7:0', True)`, write `1`), bit writes like `B3:0/1` still take any value.
- :sparkles: `get_tag_descriptions(*tag_names)` reads many Descriptions at once, a list of the same results as
  `get_tag_description` of each tag, sending one round of multi-service packets per candidate path (element,
  member, base) instead of one request per tag and path.  `get_tag_description` uses it.

## 1.3.0 (unreleased)

- :boom: **[Breaking]** a request that fails with a `CommError` (timeout, connection reset) now closes the
  connection, call `open()` again to reconnect.  A `with` block raises `CommError` if the connection cannot be opened.
- :sparkles: requests on one driver are sent one at a time, so a driver can be shared between threads
- :bug: fixed `STRING2`, empty `STRINGN`, `DATE_AND_TIME` inside structs and signed `TIME32`;
  data shorter than the type now raises `DataError`
- :bug: `configure_default_logger` replaces the handlers of a previous call instead of adding more

### CIPDriver

- :boom: **[Breaking]** `generic_message` only uses `route_path` with `unconnected_send=True`,
  any other path must be part of `request_data`
- :bug: `generic_message` replies without data (e.g. `Set_Attribute_Single`) no longer fail when `data_type`
  is set, the value is `b''`
- :bug: `list_identity` no longer uploads the tag list when called on `LogixDriver` and always closes its connection
- :sparkles: added `socket_timeout` and `connection_size` keyword arguments

### LogixDriver

- :sparkles: added `lazy_tags=True` to load tag definitions on demand instead of uploading them on connect
- :sparkles: BOOL array slices that do not start or end on a 32-bit boundary can be read and written
- :sparkles: one-dimensional arrays with more than 65,535 elements are split into several requests
- :sparkles: tag names are case-insensitive (an exact match is tried first)
- :bug: `write()` keeps the call order, pending bit masks are sent before a following whole-value write
- :bug: multi-service packets are sized by their exact request and reply bytes, a partial reply is read again
  as a fragmented read
- :bug: array indexes and instance ids above 65535 (32-bit) are encoded correctly
- :bug: writing a string or `None` to a BOOL or a bit returns an error instead of writing `True`
- :bug: a failed `open()` closes the connection, connection errors during init and tag upload are raised as `CommError`

### SLCDriver

- :bug: fixed `B3/n` bit addresses and writes to timer/counter `.PRE`/`.ACC`
- :bug: `ST` string writes send the full 84-byte element
- :bug: invalid addresses like `N7:1000` are rejected instead of being read as another address
- :sparkles: uses the standard Forward Open directly

## 1.2.16

- :sparkles: added `DT`, `LDT` and `TIME32` data types #332

### LogixDriver

- :bug: `get_plc_time` reads the UTC system time (attribute 6) and returns a timezone-aware `datetime`,
  in local time unless `tz` is given #276 #306
- :sparkles: added `tag_namespace_filter` to only upload tags whose name starts with a prefix #312

### SLCDriver

- :bug: fixed odd-length string writes and garbage data on string reads #331

## 1.2.14

- :sparkles: add support for hostnames in connection path

## 1.2.13

### CIPDriver
- :sparkles: add ability to specify broadcast address for `discover()` #292 @tlf30

## 1.2.11

- :sparkles: update vendor id list #257 @PhilippHaefele

## 1.2.10

### CIPDriver
- :sparkles: support port customization in the connection path
- :sparkles: support comma delimiters in the connection path

## 1.2.9

### SLCDriver
- :sparkles: added `get_datalog_queue` method @ddeckerCPF

## 1.2.8

### LogixDriver

- :bug: fixed issue reading single elements >32 from BOOL arrays

## 1.2.7

### LogixDriver

- :bug: fixed issue with program-scoped tags in `get_tag_info` #216

## 1.2.6

### LogixDriver

- :bug: fixed issue handling BOOLs in some predefined types #197

## 1.2.5

### LogixDriver

- :bug: fixed issue parsing struct definitions for predefined types for v32+ #186

## 1.2.4

### LogixDriver

- :bug: fixed issue for BOOL members inside structures that was introduced as part of 1.2.3 #182

## 1.2.3

### LogixDriver

- :bug: fixed issue with bit-level access to integers inside nested structs #170

## 1.2.2

### CIPDriver

- :sparkles: added support for string CIP paths in `generic_message` for `route_path`
- :bug: fixed bug where errors during discovery prevent any results from being returned
- :bug: fixed issue where `get_module_info` would always use first hop in path instead of the last

### LogixDriver

- :bug: fixed issue with multi-request message size tracking being off by 2 bytes
- :bug: fixed issue with AOI structure handling with > 8 BOOL members being mapped to types larger than a USINT (SISAutomationIMA)

## 1.2.1

- :sparkles: added ability to configure custom logger via the `configure_default_logger` function


## 1.2.0

- :bug: fixed issue with logging configuration
- :art: formatted project with black
- :memo: misc. documentation updates

### LogixDriver

- :bug: fixed issue with writing a tag multiple times failing after the first write
- :sparkles: added `tags_json` property

### SLCDriver

- :bug: fixed issue with parsing IO addresses
- :zap: improved address parsing speed by pre-compiling regex



## 1.1.1

### LogixDriver

- :bug: fixed read/write errors by preventing program-scoped tags from using instance ids in the request


## 1.1.0

### LogixDriver

- :bug: fixed bugs in handling of built-in types (TIMER, CONTROL, etc)
- :bug: fixed bugs in structure tag handling when padding exists between attributes
- :sparkles: changed the meaning of the element count for BOOL arrays
    - Previously, the `{#}` referred to the underlying `DWORD` elements of the `BOOL` array.
      A `BOOL[64]` array is actually a `DWORD[2]` array, so `array{1}` translated to BOOL elements
      0-31 or the first `DWORD` element. Now, the `{#}` refers to the number of `BOOL` elements.  So
      `array{1}` is only a single `BOOL` element and `array{32}` would be the 0-31 `BOOL` elements.
    - Refer to [BOOL arrays](reading-writing.md#bool-arrays-and-bit-strings) for limitations on writing.

## 1.0.1

- :bug: Fixed incorrect/no error in response Tag for some failed requests in a multi-request
- :recycle: Minor refactor to status and extended status parsing



## 1.0.0

- :sparkles: New type system to replace the `Pack` and `Unpack` helper classes
    - New types represent any CIP type or object and allow encoding and decoding of values
    - Allows users to create their own custom types
    - :boom: **[Breaking]** `generic_message` replaced the `data_format` argument with `data_type`, see documentation for details.
- :sparkles: Added a new `discover()` method for finding Ethernet/IP devices on the local network
- :sparkles: Added a `configure_default_logger` method for simple logging setup
    - Packet contents are now logged using a custom `VERBOSE` level
- :art: Internal package structure changed.
- :recycle: Lots of refactoring, decoupling, etc
- :white_check_mark: Increased test coverage
- :memo: New and improved documentation
    - :construction: Still a work-in-progress


### Logix Driver

- :triangular_flag_on_post: Upload of program-scoped tags is now enabled by default
    - Use `init_program_tags=False` in initializer for to upload controller-scoped only tags
- :boom: Removed the `init_info` and `micro800` init args and the `use_instance_ids` property
    - These have all been automatic for awhile now, but were left for backwards compatibility
    - If you need to customize this behavior, override the `_initialize_driver` method
