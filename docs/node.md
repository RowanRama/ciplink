# Node.js

The npm package `@ciplink/node` is a native Node.js addon built with [napi-rs](https://napi.rs) directly on the Rust core
(not on the C library), wrapped in an idiomatic TypeScript API: promises, `EventEmitter` events, async iterators,
`AbortSignal` and a typed `CiplinkError`. It covers every driver: Logix, SLC, plain CIP, Modbus TCP and RTU,
S7comm-plus, classic S7 and the OPC UA client, plus trends, the tag server and the adapter.

## Getting started

```sh
npm install @ciplink/node
```

Node.js 18 or later (N-API 8). The package ships TypeScript types. Prebuilt native addons come as optional platform
packages, one of which npm installs for you: `@ciplink/node-win32-x64-msvc`, `@ciplink/node-linux-x64-gnu`,
`@ciplink/node-linux-arm64-gnu` and `@ciplink/node-darwin-arm64`. On any other platform, build from source (below).

```ts
import { LogixDriver } from '@ciplink/node'

const plc = new LogixDriver('192.0.2.10')
await plc.open()
const counter = await plc.read('Counter')              // { ok, tag, value, type, error }
console.log(counter.ok ? counter.value : counter.error?.message)
await plc.write({ Counter: 0, 'Tank.Setpoint': 75.5 })
await plc.close()
```

CommonJS works too: `const { LogixDriver } = require('@ciplink/node')`.

## Reading and writing

Every driver class has the same calls. `read` and `write` take one tag or many and return one result per tag, in
order. A failed tag is data (its `error`), not a rejection: the promise rejects only when the whole call fails.

```ts
const one = await plc.read('dint1')                    // Tag
const many = await plc.read(['dint1', 'udt1', 'ary[0]{10}'])   // Tag[]
await plc.write('dint1', 5)                            // Tag
await plc.write([['dint1', 5], ['str1', 'hi']])        // Tag[], in order
await plc.write({ dint1: 5, str1: 'hi' })              // the same
```

A result is `{ ok, tag, value, type, error }`; `error` is `null` or `{ message, kind, status, ext, comm }` with
`kind` one of `not_found`, `bad_value`, `bad_request`, `access`, `refused`, `table_changed`, `comm`, `device`,
`other` (see [Values and results](values.md) and [Errors](errors.md)).

### Values, BigInt and Buffer

| Tag type | JavaScript value read | Written from |
|---|---|---|
| BOOL, a bit | `boolean` | `boolean` (or 0 / 1) |
| SINT, INT, DINT, USINT, UINT, UDINT (and Modbus, S7, OPC UA integers up to 32 bits) | `number` | `number` or `bigint` |
| LINT, ULINT (any 64-bit integer) | `bigint`, always | `bigint`, or a safe-integer `number` (within ±`Number.MAX_SAFE_INTEGER`) |
| REAL, LREAL | `number` (NaN and infinities included) | `number` (a whole number works too) |
| strings | `string` | `string` |
| S7 date and time types (DATE, TIME_OF_DAY, DTL, ...) | ISO 8601 `string` | `string`, or a `Date` (its UTC time) |
| raw bytes (a generic message's reply data) | `Buffer` | `Buffer` or `Uint8Array` |
| arrays | `Array` | `Array` |
| UDTs, structures | plain object, members in order | plain object |

A 64-bit tag reads as `bigint` whatever its value, so its type never depends on the data. A `number` written is an
integer when it is a safe integer (`2`, `2.0`, up to ±`Number.MAX_SAFE_INTEGER`), otherwise a float; the driver
checks the range against the tag's type. A whole `number` beyond the safe range may already be a different integer
than the one written, so it is a float: an integer tag refuses it (`bad_value`, saying to pass a `bigint`), a REAL or
LREAL tag takes it. Write such integers as `bigint` (`2n ** 53n + 1n`), which is exact. `null` and `undefined` are
refused (`invalid_argument`). A `Date` writes as `toISOString()` without the `Z`, the form the S7 drivers take.

A write's result echoes the value in the form it was given: a `number` written comes back a `number`, even to a
64-bit tag, so a write result (a Node-RED message, say) goes through `JSON.stringify` unless a `bigint` was written.

## Per driver

=== "Logix"

    ```ts
    import { LogixDriver } from '@ciplink/node'
    const plc = new LogixDriver('192.0.2.10/0', { initProgramTags: false })
    await plc.open()
    await plc.read('Program:Main.Speed')
    plc.tags()                       // uploaded tag definitions; plc.dataTypes(), plc.info()
    await plc.tagList({ program: '*' })
    const clock = await plc.getPlcTime()    // value is a Date; clock.microseconds the exact bigint
    await plc.genericMessage({ service: 0x0e, classCode: 1, instance: 1, attribute: 7, connected: false })
    ```

=== "SLC / MicroLogix"

    ```ts
    import { SlcDriver } from '@ciplink/node'
    const slc = new SlcDriver('192.0.2.20')
    await slc.open()
    await slc.read(['N7:0', 'F8:1{4}', 'B3:0/2'])
    await slc.getProcessorType()
    ```

=== "Plain CIP"

    ```ts
    import { CipDriver } from '@ciplink/node'
    const devices = await CipDriver.discover()
    const cip = new CipDriver('192.0.2.30')
    await cip.open()
    await cip.getIdentity('bp/2')
    await cip.browsePort('', 2)
    ```

=== "Modbus"

    ```ts
    import { ModbusDriver } from '@ciplink/node'
    const mb = new ModbusDriver('tcp://192.0.2.40?unit=1', { mapFile: 'pumps.csv' })
    // RTU: 'rtu://COM3?baud=19200&parity=E', RTU over TCP: 'rtu+tcp://192.0.2.41:4001'
    await mb.open()
    await mb.read(['Pump1_Speed', 'hr100:float32', 'co5'])
    await mb.deviceInfo()
    ```

=== "S7-1500 / S7-1200"

    ```ts
    import { S7PlusDriver } from '@ciplink/node'
    const plc = new S7PlusDriver('192.0.2.50', { tlsFingerprint: 'AB:CD:...' })
    await plc.open()
    await plc.read(['Line1.Conveyor.Speed', 'Line1.Items[3]'])
    plc.certificateFingerprint
    ```

=== "Classic S7"

    ```ts
    import { S7Driver } from '@ciplink/node'
    const plc = new S7Driver('192.0.2.60', { rack: 0, slot: 2 })
    await plc.open()
    await plc.read(['DB1.DBD4:REAL', 'MW10', 'I0.1'])
    ```

=== "OPC UA"

    ```ts
    import { OpcUaDriver } from '@ciplink/node'
    const ua = new OpcUaDriver('opc.tcp://192.0.2.70:4840', { securityPolicy: 'Basic256Sha256', securityMode: 'SignAndEncrypt' })
    await ua.open()
    await ua.read('ns=2;s=Line1.Speed')
    await ua.browse()
    ```

Option names are the [guides'](sessions.md) options in camelCase (`socketTimeout`, `reconnectMin`, `maxQueue`,
`hexDump`, ...); every duration is in **milliseconds**, and `null` turns a timeout off. An option the driver does
not take is an `invalid_argument` error naming it (`unknown option tlsFingerprnt (the S7comm-plus options are
...)`), so a misspelt one is never ignored. The [trends](trends.md),
[tag server](server.md) and [adapter](adapter.md) are `plc.trend(tags, { period: 5 })`, `TagServer.start(config)`
and `new Adapter({ inputs: { 100: 8 }, ... })`. A running tag server or adapter keeps the process alive: stop it
when done.

## Subscriptions

`subscribe(tags, { interval, deadband })` polls the tags (packed with the driver's other reads) and delivers the
ones whose value or error changed, as `changes` events and as an async iterator. Close it to unsubscribe; closing
the driver ends it (`end` event, the loop finishes).

```ts
const sub = plc.subscribe(['Speed', 'Count'], { interval: 100 })
sub.on('changes', ({ time, results, dropped }) => console.log(time, results))
sub.on('error', (e) => console.error('refused:', e.message))   // optional, see below
sub.close()

for await (const changes of plc.subscribe('Speed', { interval: 100 })) {
  if (done(changes)) break        // leaving the loop closes the subscription
}
```

An open subscription keeps the process alive, like a timer. While the JavaScript thread (or the body of a
`for await` loop) is busy, changes are not queued up: each tag keeps its latest value, and the next batch's
`dropped` counts the changes it replaced.

`subscribe` returns at once and makes the subscription off the JavaScript thread (OPC UA creates it on the server,
a round trip). If that fails, the subscription ends with the `CiplinkError`: `end` gets it as its argument and
`sub.error` holds it, and an `error` listener, if there is one, gets it first (without one nothing throws, unlike
a plain EventEmitter). In a `for await` loop the next step throws it. Invalid arguments and a driver kind without subscriptions still throw from
`subscribe` itself.

## Connection events and reconnect

After an open link is lost the driver reconnects in the background (`reconnect`, `reconnectMin`, `reconnectMax`).
A driver is an `EventEmitter`:

```ts
plc.on('connection', (e) => console.log(e.event, e.error, e.commKind, e.attempt, e.delay))
plc.connectionState   // 'closed' | 'connected' | 'reconnecting'
```

`connected` comes after `open` or a reconnect, `disconnected` when an open link is lost, and `reconnecting`
before each attempt (with its number and the wait in ms). Connection events never keep the process alive.

## Cancelling a call

Every `read` and `write` takes an `AbortSignal`. Aborting rejects the promise with `signal.reason` (an
`AbortError`) at once; a request still waiting in the driver's queue is never sent, one already sent finishes and
its result is dropped.

```ts
await plc.read('Speed', { signal: AbortSignal.timeout(500) })
```

`scanPort` takes one too, to stop a scan early.

## Error handling

A whole-call failure rejects with a `CiplinkError`:

```ts
import { CiplinkError } from '@ciplink/node'
try {
  await plc.open()
} catch (e) {
  if (e instanceof CiplinkError && e.kind === 'comm') console.log(e.commKind, e.message)
}
```

`kind` is `comm`, `data`, `response`, `request`, `invalid_argument`, `unsupported` (a call the driver kind does not
have, such as `read` on a `CipDriver`), `cancelled` or `internal`; `commKind` is the
[comm kind](errors.md) of a communication failure (`lost`, `timeout`, `queue_full`, `deadline`, ...), else `null`.

## Diagnostics

`plc.stats()` is the [session diagnostics](diagnostics.md) in camelCase (`requests`, `replies`, `errors`,
`timeouts`, `reconnects`, `lastError`, `rttAvg`, `queueDepth`, ...; durations in ms). `plc.resetStats()` zeroes
them. `maxQueue` and `requestDeadline` bound the queue.

The native library's log, the `hexDump` frames included, goes to a callback:

```ts
import { LogLevel, setLogCallback } from '@ciplink/node'
setLogCallback((level, target, message) => console.log(LogLevel[level], target, message), LogLevel.Debug)
const plc = new LogixDriver('192.0.2.10', { hexDump: true })   // target 'ciplink::traffic'
setLogCallback(null)                                          // off
```

The callback runs on the JavaScript thread, after the record was logged, and never keeps the process alive.

## Threading model

- Nothing blocks the event loop. Every call that can wait for a device returns a promise. Reads and writes go into
  the driver's queue and the promise settles when its session thread (a native thread, one per driver) completes
  them; reads queued together, from any caller or subscription, are sent as one read. The other calls (open, close,
  tag lists, generic messages, browsing, ...) run on a native worker pool.
- Subscriptions, connection events, port scans, adapter events and the log reach JavaScript through N-API
  thread-safe functions, so every callback runs on the JavaScript thread.
- Calls that never wait (`connected`, `connectionState`, `stats()`, `tags()`, `info()`, ...) are synchronous.
- A driver can be used from many async tasks at once; it orders the requests itself.

## How the native library is found and packaged

`@ciplink/node` contains the JavaScript, the types and a loader generated by napi-rs. At `require` the loader picks the
addon for the platform: a `ciplink.<platform>.node` file next to it (a source build), else the optional package
`@ciplink/node-<platform>` npm installed (`NAPI_RS_NATIVE_LIBRARY_PATH` overrides both). It then checks the addon's ABI
version against the JavaScript's and throws a `CiplinkError` (`unsupported`) on a mismatch, so a stale addon fails
at load rather than on a call.

From source (Rust 1.88 or later):

```sh
cd bindings/node
npm ci
npm run build          # the addon (cargo, feature "addon") into native/, the TypeScript into dist/
npm test               # node:test against ciplink-sim
npm run typecheck      # tsc --noEmit of examples/
```

The Rust crate is `crates/ciplink-node`. It is a workspace member, but its napi code builds only with its `addon`
feature, which `npm run build` turns on: with windows-gnu (MinGW) Rust, napi links against `libnode.dll`, which a
Windows Node install does not ship, so `cargo build --workspace` leaves it out. The build script handles that case
itself (it points `LIBNODE_PATH` at a copy of `node.exe`); MSVC, Linux and macOS need nothing.
