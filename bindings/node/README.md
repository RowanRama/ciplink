# ciplink for Node.js

Industrial PLC driver on the ciplink Rust core: Allen-Bradley Logix, SLC / MicroLogix and plain CIP (EtherNet/IP),
Modbus TCP and RTU, Siemens S7-1500 / S7-1200 (S7comm-plus) and classic S7, and OPC UA. Node.js 18 or later, with
TypeScript types.

```sh
npm install @ciplink/node
```

```ts
import { LogixDriver } from '@ciplink/node'

const plc = new LogixDriver('192.0.2.10')
await plc.open()
console.log(await plc.read(['Counter', 'Tank.Level']))   // [{ ok, tag, value, type, error }, ...]
await plc.write({ Counter: 0 })
for await (const changes of plc.subscribe('Counter', { interval: 100 })) console.log(changes.results)
```

Every call that waits returns a promise and never blocks the event loop; drivers are `EventEmitter`s
(`connection` events), subscriptions are events and async iterators, `read` and `write` take an `AbortSignal`, and
failed calls reject with `CiplinkError` (`kind`, `commKind`). 64-bit integers are `bigint`, raw bytes `Buffer`.

Documentation: <https://rowanrama.github.io/ciplink/node/>. License: MIT. The prebuilt addon includes
[async-opcua](https://github.com/freeopcua/async-opcua) (its OPC UA client and server), licensed under the
[Mozilla Public License 2.0](https://mozilla.org/MPL/2.0/); its source is available from that repository and from
[crates.io](https://crates.io/crates/async-opcua).

## Building from source

Needs Rust 1.88 or later.

```sh
npm ci
npm run build       # the addon (crates/ciplink-node, feature "addon") into native/, the TypeScript into dist/
npm test            # node:test against ciplink-sim (cargo builds it)
npm run typecheck   # tsc --noEmit of examples/
```
