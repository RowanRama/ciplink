# node-red-contrib-ciplink

Node-RED nodes for PLCs on the [ciplink](https://rowanrama.github.io/ciplink/) driver: Allen-Bradley Logix and
SLC 500 / MicroLogix, Modbus TCP, Siemens S7-1500 / S7-1200 over S7comm-plus, classic S7, and OPC UA servers.

```sh
cd ~/.node-red
npm install node-red-contrib-ciplink
```

- **ciplink-plc** (config): the driver, the address and the driver's options; one connection per config node,
  shared by every node that uses it, closed on redeploy.
- **ciplink read**: reads the tags of the node, or of `msg.payload`; values in `msg.payload`, per-tag errors in
  `msg.errors`.
- **ciplink write**: writes `msg.payload` to the node's tag, to `msg.topic`, or an object of `{tag: value}`.
- **ciplink subscribe**: sends a message (`msg.topic` the tag) whenever a tag changes, polled at its rate.

Each node shows the connection: green dot connected, yellow ring connecting or reconnecting, red ring down.

Documentation, flows and the node reference: <https://rowanrama.github.io/ciplink/node-red/>. Import the example
flow from the Node-RED menu: Import, Examples, node-red-contrib-ciplink.

## Development

The package depends on `ciplink` from `../node` (a `file:` dependency); build that first, then run the tests, which
start `ciplink-sim` (cargo) and a headless Node-RED:

```sh
(cd ../node && npm ci && npm run build)
npm ci
npm test
```
