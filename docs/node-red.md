# Node-RED

The npm package `node-red-contrib-ciplink` adds PLC nodes to [Node-RED](https://nodered.org): read, write and
subscribe to tags of Allen-Bradley Logix and SLC 500 / MicroLogix controllers, Modbus TCP devices, Siemens S7-1500 /
S7-1200 (S7comm-plus), classic S7 CPUs and OPC UA servers. The nodes run on the [Node.js package](node.md), so a
connection, its reconnect and the packing of reads are the driver's own.

## Install

From the editor: menu, **Manage palette**, **Install**, search for `node-red-contrib-ciplink`. Or from a shell, in
the Node-RED user directory, then restart Node-RED:

```sh
cd ~/.node-red
npm install node-red-contrib-ciplink
```

Node-RED 3.0 or later on Node.js 18 or later. The driver is a native addon, prebuilt for Windows x64, Linux x64,
Linux arm64 (a 64-bit Raspberry Pi OS) and macOS arm64; see [Node.js](node.md#how-the-native-library-is-found-and-packaged)
for any other platform.

## A first flow

Add a **ciplink read** node, open it, and next to **PLC** add a new `ciplink-plc` connection: pick the driver, type
the address, **Add**. Wire an inject node into the read node and its output into a debug node, then deploy. Every
node that uses the connection shows its state under it:

| Status | Meaning |
|---|---|
| green dot, `connected` | the link is up |
| yellow ring, `connecting` | the first open is under way |
| red ring, `disconnected` | the link is down: the first open failed (retried every 5 s) or an open link was lost |
| yellow ring, `reconnecting` | the driver is reconnecting after a lost link |
| red dot, `error` | the connection's settings are wrong (see the debug sidebar) |

This flow reads two tags every 5 seconds, writes a setpoint when its inject is clicked, and reports two tags
whenever they change (import it from the menu, **Import**, or **Import**, **Examples**, `node-red-contrib-ciplink`):

```json
--8<-- "bindings/node-red/examples/read-write-subscribe.json"
```

## ciplink-plc

The configuration node: one PLC connection, shared by every read, write and subscribe node that names it. It opens
when the flow starts and closes when the flow stops, so a redeploy (one that touches it or its nodes) closes the old
connection before the new one opens. A lost link reconnects in the background; a first open that fails is retried
every 5 seconds.

| Property | |
|---|---|
| Driver | Logix, SLC, Modbus TCP, S7comm-plus, S7 classic or OPC UA |
| Address | Logix `ip` or `ip/slot` (`192.0.2.10/0`); SLC, S7comm-plus and S7 `ip` or `ip:port`; Modbus TCP `host[:port][?unit=N]` (`tcp://` is added); OPC UA the endpoint URL, `opc.tcp://host:port/path` |
| Options | the driver's options as JSON, exactly as the [Node.js](node.md) classes take them: camelCase names, durations in milliseconds. An option the driver does not take (a misspelt `tlsFingerprint`, say) is an error on the node, naming it, and the node does not connect |
| Username, Password | OPC UA only: a username identity, kept in Node-RED's credentials store rather than the flow; empty for anonymous |

Options by driver, for example:

| Driver | Options |
|---|---|
| any | `{"reconnectMin": 100, "reconnectMax": 10000, "keepAlive": 30000}`; and `{"socketTimeout": 2000}` for all but OPC UA |
| Logix | `{"initProgramTags": false, "lazyTags": true}` |
| Modbus TCP | `{"mapFile": "/data/pumps.csv", "wordOrder": "CDAB"}` (see [Modbus](modbus.md)) |
| S7comm-plus | `{"tlsFingerprint": "AB:CD:..."}` (see [S7-1500 and S7-1200](s7plus.md)) |
| S7 classic | `{"rack": 0, "slot": 2}` (see [S7](s7.md)) |
| OPC UA | `{"timeout": 5000, "securityPolicy": "Basic256Sha256", "securityMode": "SignAndEncrypt"}` (the server certificate must be in the PKI directory's `trusted/`) (see [OPC UA client](opcua-client.md)) |

## ciplink read

Reads tags on each input message.

| Input | |
|---|---|
| `msg.payload` (string or array, optional) | the tags to read: one tag, several on separate lines, or an array. Anything else (a timestamp from an inject node, an empty string) reads the tags set in the node |

| Output | |
|---|---|
| `msg.payload` | one tag named on its own: its value. Several: `{tag: value}`, `null` for a tag that failed |
| `msg.results` | one result per tag, in order: `{ok, tag, value, type, error}` (see [Values and results](values.md)) |
| `msg.errors` | only when a tag failed: `{tag: {message, kind}}`, `kind` being `not_found`, `access`, `comm`, ... |

The other message properties pass through. When the whole read fails (the PLC is unreachable), the node reports an
error, which a **catch** node can handle, and sends nothing.

Tags are the driver's own names: `Line1.Speed`, `Program:Main.Count`, `ary[0]{10}` (Logix), `N7:0`, `F8:1{4}`
(SLC), `hr100:float32`, `co5` or a map file name (Modbus), `Line1.Conveyor.Speed` (S7comm-plus), `DB1.DBD4:REAL`,
`MW10` (S7), `ns=2;s=Line1.Speed` (OPC UA). A name may contain a comma (`Grid[1,2]`), which is why a list is one tag per
line. Values are numbers, booleans, strings, arrays and objects (UDTs); a
64-bit integer is a `BigInt`, which the debug sidebar shows but `JSON.stringify` refuses, so convert it with
`Number(...)` in a function node before a JSON, MQTT or HTTP node if its range allows.

## ciplink write

Writes tags on each input message.

| Input | |
|---|---|
| `msg.payload` | the value to write to the node's tag, or else to `msg.topic`. With neither, an object `{tag: value}` written in order |
| `msg.topic` (string, optional) | the tag, when the node has none |

| Output | |
|---|---|
| `msg.payload` | the input, unchanged |
| `msg.results` | one result per tag, in order: `{ok, tag, value, type, error}`, `value` being the value written in the form given (a number stays a number, so the message goes through `JSON.stringify`) |
| `msg.errors` | only when a tag failed: `{tag: {message, kind}}` |

Structures are written from objects, arrays from arrays. A write is never sent twice. When the whole write fails,
the node reports an error for a **catch** node and sends nothing.

## ciplink subscribe

Sends a message whenever a tag changes, starting with each tag's current value.

| Property | |
|---|---|
| Tags | one per line |
| Rate (ms) | how often the tags are read, packed with the PLC's other reads. Default 1000 |
| Deadband | numeric tags: a change smaller than this since the last value sent is not sent. Empty for none |

| Output | |
|---|---|
| `msg.topic` | the tag |
| `msg.payload` | its value, `null` when it failed |
| `msg.result` | the whole result, `{ok, tag, value, type, error}` |

The subscription starts when the PLC first connects and lasts through reconnects: a lost link sends each tag with
its error (kind `comm`), then its value once the link is back. With OPC UA the tags are monitored items and the
server reports changes at the rate. If the PLC refuses the subscription (an OPC UA server with no subscriptions to
spare), the node reports an error for a **catch** node and shows a red "subscribe failed" status. See
[Subscriptions](sessions.md).

## Development

The package is `bindings/node-red`. It depends on the Node.js package in `bindings/node` through a `file:`
dependency, so build that first. The tests (mocha with `node-red-node-test-helper`) run the nodes against
`ciplink-sim`, and start a headless Node-RED to check that the package loads and its edit dialogs and help are
served:

```sh
(cd bindings/node && npm ci && npm run build)
cd bindings/node-red
npm ci
npm test
```

A release packs `node-red-contrib-ciplink-<version>.tgz` with the dependency set to `ciplink` of the same version,
and publishes it to npm after the `@ciplink/node` package when the `NPM_TOKEN` secret is set.
