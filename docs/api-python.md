# Python API

Generated from the docstrings of the `ciplink` package. The other languages are described in
[Other languages](api.md).

## Drivers

::: ciplink.LogixDriver

::: ciplink.SLCDriver

::: ciplink.CIPDriver

## Modbus

`ModbusDriver` talks Modbus TCP (`tcp://host[:port][?unit=N]`), RTU on a serial port
(`rtu://COM3?baud=19200&parity=E&data=8&stop=1&unit=N`) and RTU frames over TCP for serial gateways
(`rtu+tcp://host[:port][?unit=N]`). It runs on the same session as `LogixDriver`: `read_async`, `write_async`,
`subscribe`, `on_connection`, `connection_state` and `reconnect` work as described below, and reads queued
together (from several tasks, threads or subscriptions) are merged into the fewest Modbus requests.

Modbus has no tag names, so a **map file** gives them, one CSV row per tag:

```csv
# Pump skid. Addresses are 0-based: holding register 40001 is "holding,0".
name,area,address,type,count,order,unit,scale,offset,units,description,writable
Pump1_Speed,holding,0,float32,,CDAB,,,,rpm,Pump 1 speed setpoint,
Pump1_Run,coil,0,bool,,,,,,,Pump 1 run command,
Pump1_Fault,discrete,3,bool,,,,,,,"Pump 1 fault, any cause",
Tank_Level,input,10,int16,,,,0.1,,%,Tank level (0.1 % per count),
Totals,holding,100,uint32,4,,,,,m3,Daily totals of the last 4 days,
Recipe,holding,200,string,16,,,,,,Active recipe name,
Drive_Status,holding,300,uint16,,,,,,,Drive status word,false
Horn,holding,301.4,bool,,,,,,,Horn bit in the control word,
Valve2_Open,coil,10,bool,,,2,,,,Valve on gateway unit 2,
```

- `area`: `coil`, `discrete`, `holding`, `input`. `address`: the 0-based protocol address (`301.4` is bit 4 of
  holding register 301). `type`: `bool`, `int16`, `uint16`, `int32`, `uint32`, `int64`, `uint64`, `float32`,
  `float64`, `string` (`count` is its length in characters).
- `order`: `ABCD` (Modbus standard), `CDAB`, `BADC`, `DCBA`; empty: the driver's `word_order`. `unit`: empty for the
  path's unit. A row with `scale`/`offset` reads as `LREAL` (raw x scale + offset) and is written back unscaled.
- `writable` defaults to true for coils and holding registers; discrete and input rows are always read-only.

Anything not in the map is a **plain address**: `area offset[.bit][:type[:order]][{count}][@unit]` with area `co`,
`di`, `hr` or `ir`, e.g. `hr0`, `hr100:float32:cdab`, `hr200:int16{10}`, `hr300:string{20}`, `hr10.4`, `co0{16}`,
`di7@3`. Addresses are 0-based: Modicon `40001` is `hr0`, `30011` is `ir10`.

```python
from ciplink import ModbusDriver

with ModbusDriver("tcp://10.0.0.9?unit=1", "skid.csv") as plc:
    speed, level = plc.read("Pump1_Speed", "Tank_Level")        # Tag objects, as for Logix
    plc.read("Totals[2]", "Drive_Status.5", "hr400:int32")      # elements, bits and plain addresses
    plc.write(("Pump1_Speed", 1450.0), ("Horn", True))          # FC16, then FC22 (mask write)
    print(plc.tags["Tank_Level"]["description"], plc.device_info())
    with plc.subscribe("Tank_Level", "Pump1_Fault", interval=0.5) as sub:
        for tags in sub:
            print([(t.tag, t.value, t.error) for t in tags])
```

A Modbus exception is the tag's `error` (a `TagError` whose `status` is the exception code, e.g. `NOT_FOUND`
for 02 illegal data address); a device that refuses one tag of a merged read gets each of its tags read again
alone, so one bad row never fails its neighbours (for devices with holes in their register map, `max_gap=0`
avoids the retry). `keep_alive="auto"` (the default) sends FC08 after 30 s idle over TCP and nothing on a serial
port; `keep_alive_address="hr0"` reads that address instead, for devices that do not answer FC08.

::: ciplink.ModbusDriver

## Siemens S7-1500 / S7-1200 (S7comm-plus)

`S7PlusDriver` talks S7comm-plus over TLS to CPUs with secure PG/HMI communication (S7-1500 firmware 2.9 and
later, S7-1200 4.5 and later). It runs on the same session as `LogixDriver`: `read_async`, `write_async`,
`subscribe`, `on_connection`, `reconnect` and `keep_alive` (15 s by default) work as described below.

```python
from ciplink import S7PlusDriver

with S7PlusDriver("10.20.30.40") as plc:
    print(plc.name, plc.certificate_fingerprint)      # "AB:CD:..." of the PLC certificate
    speed = plc.read("Line1.Conveyor.Speed")         # TIA names: DB.member, arrays by index
    tags = plc.read("Line1.Items[3]", '"Line1".Count', "StartButton")   # PLC tags (I/Q/M) by bare name
    plc.write("Line1.Conveyor.Speed", 2.5)
    plc.write(("Line1.Recipe.Name", "Mix2"), ("Mode", 3))
    print(plc.read("Line1.Stamp").value)              # DTL: "2026-11-18T16:34:46.100000000"
    symbols = plc.tag_list()                          # flat list: name, type, dims, access, crc, HMI flags
    print(plc.get_tag_info("Line1.Items"), plc.get_plc_info())
```

- Reads are batched by the PLC's item limit (100 items per request on most CPUs); a tag that fails has its
  `error` set and the others are unaffected.
- `tags` holds the data blocks and the I, Q and M PLC tags; `data_types` the structure types they use.
  A data block's comment is its `description` in `tags` (None without one); member comments are not read.
  `tags_version` changes whenever a browse finds a different symbol table.
- The certificate is not verified by default. To pin it, pass the fingerprint seen once:
  `S7PlusDriver("10.20.30.40", tls_fingerprint="AB:CD:...")`; another certificate fails `open` with a
  `CommError`.
- Not writable as a whole: structures (except DTL), arrays of structures, BOOL arrays, and arrays of STRING,
  WSTRING, DATE_AND_TIME or DTL; write their members or elements (a single STRING, WSTRING, DATE_AND_TIME or DTL
  is writable). A whole multi-dimensional array reads as one flat list, last index fastest (`Grid[0,0]`, `Grid[0,1]`, ...); its elements
  read and write by name (`Line1.Grid[2,5]`).

::: ciplink.S7PlusDriver

## S7Driver

A Siemens S7-300 / S7-400, or an S7-1200 / S7-1500 with PUT/GET enabled, over classic S7comm. See
[Siemens S7 (classic S7comm)](s7.md) for the address syntax, the types and setting up the CPU.

```python
from ciplink import S7Driver

with S7Driver("192.0.2.50", rack=0, slot=2) as plc:
    speed, label = plc.read("DB1.DBD0:REAL", "DB2.DBB0:STRING[20]")
    plc.write(("DB1.DBW4:INT", -3), ("Q0.0", True))
    print(plc.pdu_size, plc.get_plc_info())
```

::: ciplink.S7Driver

## OPC UA

`OpcUaDriver` is a client for any OPC UA server; see [OPC UA client](opcua-client.md) for security, the NodeId
syntax and the type mapping. It runs on the same session as `LogixDriver`; its subscriptions are OPC UA monitored
items.

```python
from ciplink import OpcUaDriver

with OpcUaDriver("opc.tcp://192.0.2.50:4840", security_policy="Basic256Sha256", security_mode="SignAndEncrypt",
                 username="operator", password="...", pki_dir="C:/ProgramData/myapp/pki") as ua:
    print(ua.read("ns=2;s=Line1.Speed", "nsu=urn:example:plc;s=Line1.Count"))
    ua.write("ns=2;s=Line1.Speed", 2.5)
    for node in ua.browse("ns=2;s=Line1"):
        print(node["node_id"], node["data_type"])
```

::: ciplink.OpcUaDriver

## Async, subscriptions and connection events

`LogixDriver` and `SLCDriver` do all their I/O on one session thread per driver. The sync methods (`read`,
`write`, ...) are unchanged; they queue their request and wait for it with the GIL released, so threads can share
a driver. On top of them:

```python
import asyncio
from ciplink import LogixDriver

async def main(plc):
    # reads queued while the driver is busy, from any task or thread, go out as one read
    a, b = await asyncio.gather(plc.read_async("Tag1"), plc.read_async("Tag2", "Tag3"))
    await plc.write_async("Tag1", 5)          # writes run in the order they were made, never sent twice

with LogixDriver("10.20.30.100") as plc:
    plc.on_connection(lambda e: print(e.event, e.error, e.attempt, e.delay))
    asyncio.run(main(plc))

    with plc.subscribe("Tag1", "Tag2", interval=0.5, deadband=0.1) as sub:
        for tags in sub:                       # or: async for tags in sub, or callback=f
            print([(t.tag, t.value, t.error) for t in tags])
```

- `read_async` and `write_async` take the arguments of `read` and `write` and give the same results. Cancelling
  the awaiting task (an `asyncio.wait_for` that times out, say) takes the request back if it is still queued, so it
  is never sent; one already sent finishes.
- `subscribe` delivers only the tags that changed (the first delivery has every tag). A tag that fails is
  delivered with its `error` set, and again once it reads fine. A slow consumer gets the latest value of each
  changed tag, and `sub.dropped` counts the older changes the last delivery replaced. Keep the `Subscription`:
  dropping it unsubscribes. Closing the driver ends every subscription.
- Callbacks (`callback=`, `on_connection`) run on the driver's callback thread, never on the thread doing I/O, so
  they may call the driver. An exception in a callback is reported as unraisable and dropped.
- `reconnect=True` (default): after an open connection is lost the driver reconnects in the background, waiting
  0.1 s, then doubling up to 10 s between attempts. The request that found the link lost raises its
  `CommError`; while reconnecting, reads, writes and subscription polls raise `CommError("not connected,
  reconnecting: ...")` at once. `close()` stops reconnecting and fails queued requests with
  `CommError("driver closed")`.
- `keep_alive=30.0` (seconds, None for never): after this long without a request the driver sends a small one,
  so an idle connection is not dropped.
- `connection_state` is `'closed'`, `'connected'` or `'reconnecting'`.

::: ciplink.Subscription

::: ciplink.ConnectionEvent

## Results

::: ciplink.Tag

::: ciplink.ErrorKind

::: ciplink.TagError

## Trends

::: ciplink.Trend

::: ciplink.TrendSample

::: ciplink.TrendPen

## Adapter

::: ciplink.adapter.Adapter

## Tag server

::: ciplink.server.TagServer

## Metadata credentials

::: ciplink.LogixMetadataCredentials

## Exceptions

::: ciplink.exceptions
    options:
      show_root_heading: false
      members: [PycommError, CommError, DataError, BufferEmptyError, ResponseError, RequestError]

## Data types

The CIP types used to decode generic message replies (`data_type=`) and to encode request data.

::: ciplink.cip.data_types
    options:
      show_root_heading: false

::: ciplink.custom_types
    options:
      show_root_heading: false

## Lookup tables and low-level modules

Besides the classes above, these modules are part of the package and keep their pycomm3 names:

| Module | What |
|---|---|
| `ciplink.cip` | the data types above, CIP services and class codes ([CIP reference](cip-reference.md)), path segments, and the tables of `ciplink.cip.status_info` |
| `ciplink.cip.status_info` | dicts of status and identity texts: `SERVICE_STATUS` and `EXTEND_CODES` (CIP general and extended status), `STATUS` (encapsulation), `PCCC_ERROR_CODE`, `VENDORS` and `PRODUCT_TYPES` (by code and by name), `STATES`, `KEYSWITCH`, `EXTERNAL_ACCESS` |
| `ciplink.packets` | request and response packets, for `CIPDriver.send`; `ciplink.packets.util` has `request_path`, `get_service_status`, `get_extended_status`, `status_kind`... |
| `ciplink.const`, `ciplink.logger`, `ciplink.exceptions`, `ciplink.tag` | constants, logging setup ([Logging](logging.md)), exceptions and results |

The status tables and texts are the Rust core's (the same tables every binding uses), built into these dicts when
the package is imported:

```python
from ciplink.cip import SERVICE_STATUS, VENDORS
from ciplink.packets.util import get_service_status

print(SERVICE_STATUS[0x0F], VENDORS[1])      # Permission denied, Rockwell Automation/Allen-Bradley
print(get_service_status(0x05))
```
