# Go

The Go package `github.com/RowanRama/ciplink/bindings/go` (package `ciplink`) calls the C library through cgo. Every
driver is there: Logix, SLC 500 / MicroLogix, plain CIP, Modbus TCP and RTU, Siemens S7comm-plus and classic S7,
the OPC UA client, plus the adapter, controller trends and the tag server. All protocol work happens in the Rust
core, so a Go read sends the same bytes as a Python or C# read. The API reference is the package's doc comments
(`go doc github.com/RowanRama/ciplink/bindings/go`).

## Getting started

You need Go 1.21 or later and a C compiler for cgo: `gcc` on Linux, MinGW-w64 `gcc` on Windows, Xcode's `clang` on
macOS.

1. Get the C library: download `ciplink-ffi-<version>-<platform>` from the
   [releases page](https://github.com/RowanRama/ciplink/releases), or build it from a checkout with
   `cargo build --release -p ciplink-ffi` (into `target/release`).
2. Add the module: `go get github.com/RowanRama/ciplink/bindings/go` (its versions are the repository tags
   `bindings/go/vX.Y.Z`; `go get ...@vX.Y.Z` takes the version without the prefix). Use the module and the C library
   of the same release.
3. Tell cgo where the library is, and make it loadable at run time:

    === "Linux / macOS"

        ```sh
        export CGO_LDFLAGS="-L/opt/ciplink/lib -Wl,-rpath,/opt/ciplink/lib"
        go build ./...
        ```

        The rpath records the directory in your program, so it finds `libciplink.so` (`libciplink.dylib`) without
        `LD_LIBRARY_PATH`. Leave it out if you install the library where the system looks anyway.

    === "Windows"

        ```powershell
        $env:CGO_LDFLAGS = "-LC:/ciplink/lib"
        go build ./...
        ```

        In cmd.exe: `set CGO_LDFLAGS=-LC:/ciplink/lib`; in Git Bash: `export CGO_LDFLAGS=-LC:/ciplink/lib`.

        The package links `ciplink.dll` itself (with `-l:ciplink.dll`, so MinGW never picks the MSVC static
        library `ciplink.lib` beside it). Ship `ciplink.dll` next to your `.exe`, or put its folder on `PATH`.

Inside this repository nothing needs setting: the package's `#cgo` lines point at `target/release` and, on Linux and
macOS, record it as the rpath. On Windows put `target\release` on `PATH` before `go test`.

```go
package main

import (
	"context"
	"fmt"
	"log"
	"time"

	ciplink "github.com/RowanRama/ciplink/bindings/go"
)

func main() {
	plc, err := ciplink.NewLogix("192.0.2.10", ciplink.LogixOptions{})
	if err != nil {
		log.Fatal(err)
	}
	defer plc.Close()
	if err := plc.Open(); err != nil {
		log.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	tags, err := plc.Read(ctx, "Counter", "Tank.Level")
	if err != nil {
		log.Fatal(err)
	}
	for _, t := range tags {
		if t.OK() {
			fmt.Println(t.Name, "=", t.Value, t.Type)
		} else {
			fmt.Println(t.Name, "failed:", t.Err())
		}
	}
	_, err = plc.Write(ctx,
		ciplink.WriteItem{Tag: "Counter", Value: 0},
		ciplink.WriteItem{Tag: "Tank.Setpoint", Value: 75.5})
	if err != nil {
		log.Fatal(err)
	}
}
```

A driver is made closed: `Open` connects, `Disconnect` closes the connection (the driver can be opened again) and
`Close` frees the driver. Options are structs whose zero value keeps every default.

## Drivers

The fragments below leave out error handling and assume a `ctx context.Context`. Every driver embeds `*ciplink.Driver`, which has what they share: `Open`, `Disconnect`, `Close`, `Read`, `ReadTag`,
`Write`, `WriteTag`, `Subscribe`, `ConnectionEvents`, `ConnectionState`, `Stats`, `ResetStats`, `SocketTimeout` and
`SetSocketTimeout`. `LogixDriver` and `SLCDriver` also embed `CIPDriver` (connection size, generic messages, raw
frames, browsing).

### Logix

```go
plc, _ := ciplink.NewLogix("192.0.2.10/0", ciplink.LogixOptions{
	SessionOptions: ciplink.SessionOptions{SocketTimeout: 3 * time.Second},
	LazyTags:       true,
})
defer plc.Close()
_ = plc.Open()
r, _ := plc.ReadTag(ctx, "Recipe")                 // a structure: r.Value is a ciplink.Struct
speed, _ := r.Value.(ciplink.Struct).Get("Speed")
_, _ = plc.WriteTag(ctx, "Recipe", map[string]any{"Speed": 12.5, "Batch": 7, "Name": "MIX-A"})
_, _ = plc.WriteTag(ctx, "Totals[0]{3}", []int32{1, 2, 3})
tags, _ := plc.Tags()                             // the tag list, as in Python's plc.tags
when, _ := plc.PLCTime()
descriptions, _ := plc.TagDescriptions([]string{"Counter"}, 0x7F, "")
trend, _ := plc.Trend([]string{"Tank.Level", "Pump.Running"}, ciplink.TrendOptions{Period: 10 * time.Millisecond})
defer trend.Close()
samples, _ := trend.Read()
```

See [Reading and writing tags](reading-writing.md), [Tag list and controller info](tag-list.md),
[Tag descriptions](descriptions.md) and [Trends](trends.md) for what each call does.

### SLC 500 and MicroLogix

```go
slc, _ := ciplink.NewSLC("192.0.2.11", ciplink.SLCOptions{})
defer slc.Close()
_ = slc.Open()
tags, _ := slc.Read(ctx, "N7:0", "F8:1{4}", "B3:0/5")
files, _ := slc.FileDirectory() // map["N7"] = {Elements, Length}
```

### Plain CIP: generic messages and browsing

```go
cip, _ := ciplink.NewCIP("192.0.2.10", ciplink.CIPOptions{})
defer cip.Close()
_ = cip.Open()
r, _ := cip.GenericMessage(ciplink.Message{Service: 0x0E, Class: 1, Instance: 1, Attribute: 7, Name: "product_name"})
reply := r.Value.([]byte)
slots, _ := cip.BrowsePort("", 1, nil, 0)  // the backplane's slots, like RSWho
_ = cip.ScanPort("", 2, nil, 16, func(node ciplink.Object) bool {
	fmt.Println(node["route"], node["identity"])
	return true // false stops the scan
})
devices, _ := ciplink.Discover("") // ListIdentity broadcast
```

`GenericMessage` sends unconnected unless `Connected` is set. See [Generic CIP messages](generic-messaging.md) and
[Discovering and browsing devices](browsing.md).

### Modbus TCP and RTU

```go
mb, _ := ciplink.NewModbus("tcp://192.0.2.20:502?unit=1", ciplink.ModbusOptions{MapFile: "pumps.csv"})
defer mb.Close()
_ = mb.Open()
tags, _ := mb.Read(ctx, "Pump1_Speed", "hr100:float32", "co5")
_, _ = mb.WriteTag(ctx, "Horn", true)
info, _ := mb.DeviceInfo(-1)                   // FC43 / MEI 14 of the path's unit
reply, _ := mb.SendPDU(-1, []byte{3, 0, 0, 0, 1}) // a raw PDU
```

`rtu://COM3?baud=19200&parity=E` is RTU on a serial port and `rtu+tcp://host:port` RTU frames over TCP. See
[Modbus TCP and RTU](modbus.md).

### Siemens S7-1500 and S7-1200 (S7comm-plus)

```go
// the PLC certificate's SHA-256 (its Fingerprint() after a first open); a malformed one is a StatusRequest error
plc, err := ciplink.NewS7Plus("192.0.2.30", ciplink.S7PlusOptions{TLSFingerprint: "ab:cd:..."})
if err != nil {
	log.Fatal(err)
}
defer plc.Close()
if err := plc.Open(); err != nil {
	log.Fatal(err) // a certificate other than the pinned one is a StatusComm error naming both fingerprints
}
tags, _ := plc.Read(ctx, "Line1.Conveyor.Speed", "Line1.Items[3]", "StartButton")
symbols, _ := plc.TagList() // numbers as int64
fingerprint, _ := plc.Fingerprint()
```

See [Siemens S7-1500 and S7-1200](s7plus.md).

### Siemens S7 (classic S7comm)

```go
plc, _ := ciplink.NewS7("192.0.2.31", ciplink.S7Options{Rack: 0, Slot: ciplink.Int(2)})
defer plc.Close()
_ = plc.Open()
tags, _ := plc.Read(ctx, "DB1.DBD0:REAL", "DB1.DBW4:INT", "MW10", "I0.1")
cpu, _ := plc.PLCInfo()
```

See [Siemens S7 (classic S7comm)](s7.md).

### OPC UA client

```go
ua, _ := ciplink.NewOPCUA("opc.tcp://192.0.2.40:4840/", ciplink.OPCUAOptions{
	SecurityPolicy: "Basic256Sha256", SecurityMode: "SignAndEncrypt",
	Username: "operator", Password: "secret",
})
defer ua.Close()
_ = ua.Open()
tags, _ := ua.Read(ctx, "ns=2;s=Line1.Speed", "i=2258")
children, _ := ua.Browse("") // the Objects folder
```

See [OPC UA client](opcua-client.md).

### Adapter and tag server

```go
a, _ := ciplink.StartAdapter(ciplink.AdapterConfig{
	Inputs: map[uint32]int{100: 8}, Outputs: map[uint32]int{150: 4}, ProductName: "Station",
})
defer a.Close()
_ = a.SetInput(100, []byte{1, 2, 3})
for {
	e, err := a.NextEvent(ciplink.Forever) // nil once the adapter stops
	if err != nil || e == nil {
		break
	}
	if e.Kind == "output" {
		data, run, _ := a.Output(e.Instance)
		fmt.Println(data, run)
	}
}

server, _ := ciplink.StartTagServer("tagserver.toml", ciplink.TagServerOptions{})
defer server.Close()
```

See [Adapter (I/O device)](adapter.md) and [Tag server](server.md).

## Subscriptions and connection events

`Subscribe` reads its tags every interval, packed with the driver's other reads, and sends the tags that changed on
its channel `C` (every tag the first time). A slow receiver never falls behind: the library keeps one pending result
per tag, the latest, and `Batch.Dropped` counts the changes it replaced. `C` closes when you call `Close` or when the
driver disconnects or closes; then `Err` says why.

`ConnectionEvents` returns a channel of the link's changes: `connected` (on `Open` and after a reconnect),
`disconnected` when an open link is lost, and `reconnecting` before each attempt, with the attempt number, the
wait before it and why the link is down. Call it before `Open` to see the first `connected`. `Disconnect` and a
failed `Open` send no event; `Close` closes the channel.

```go
events, _ := plc.ConnectionEvents()
_ = plc.Open()
sub, _ := plc.Subscribe([]string{"Counter", "Tank.Level"}, ciplink.SubscribeOptions{Interval: 100 * time.Millisecond})
defer sub.Close()
for {
	select {
	case batch, open := <-sub.C:
		if !open {
			log.Println("subscription ended:", sub.Err())
			return
		}
		for _, t := range batch.Tags {
			fmt.Println(t)
		}
	case e := <-events:
		fmt.Println("link:", e.Kind, e.Attempt, e.Delay, e.Error, e.Comm)
	}
}
```

A Logix, SLC, Modbus, S7 or OPC UA driver reconnects by itself after an open link is lost (turn it off with
`SessionOptions.NoReconnect`); reads and writes made meanwhile fail at once with a `StatusComm` error. See
[Async, subscriptions and reconnect](sessions.md).

## Contexts and cancelling

`Read` and `Write` queue the request in the driver and wait for it. When the context ends first:

- a request still waiting in the queue is taken back: it is never sent, and the call returns an `*Error` of status
  `StatusCancelled` that wraps `ctx.Err()` (`errors.Is(err, context.Canceled)` holds);
- a request already sent finishes in the background (a write may be written) and the call returns `ctx.Err()`.

`SessionOptions.MaxQueue` and `RequestDeadline` bound the queue: a request beyond `MaxQueue` fails at once, and one
that waited longer than `RequestDeadline` fails without being sent, both with `StatusComm`.

## Values

A `Tag`'s `Value` is `nil`, `bool`, `int64` (`uint64` above `math.MaxInt64`), `float64`, `string`, `[]byte` (raw
bytes), `[]any` for an array and `ciplink.Struct` for a structure (its members in order; `Get` and `Map` help).
`Write` takes those, any Go integer or float type, slices and arrays, and maps with string keys for structures. A
float is always sent as a float, so `2.0` writes a REAL or LREAL, never an integer. `ParseValue` and `FormatValue`
convert by hand. See [Values and results](values.md).

## Errors

There are two kinds of failure, as in every binding:

- A call that fails as a whole returns an `*ciplink.Error` with a `Status` and the library's message. Each
  status is an error value to match: `errors.Is(err, ciplink.StatusComm)`.
- One tag that failed in a read or write is data: the call succeeds and that tag's `Error` is a `*ciplink.TagError`
  with a `Kind` (`not_found`, `bad_value`, `access`, `comm`, ...) and, for a communication failure, a `Comm` kind
  (`timeout`, `lost`, `reconnecting`, ...). `t.Err()` returns it as an `error` (nil on success), and the kinds are
  error values too.

```go
tags, err := plc.Read(ctx, "Counter", "Missing")
switch {
case errors.Is(err, ciplink.StatusComm):
	log.Println("no connection:", err)
case err != nil:
	log.Println("failed:", err)
}
for _, t := range tags {
	if errors.Is(t.Err(), ciplink.KindNotFound) {
		log.Println(t.Name, "does not exist")
	}
	var te *ciplink.TagError
	if errors.As(t.Err(), &te) && te.Status != nil {
		log.Printf("%s: CIP status %#x", t.Name, *te.Status)
	}
}
```

See [Errors](errors.md) for what each status and kind means.

## Diagnostics and logging

`Stats` returns a driver's `SessionStats` (frames, errors, timeouts, rejected requests, reconnects, round trips,
queue depth, bytes, Modbus CRC errors) and never waits for I/O; `ResetStats` zeroes them. See
[Connection diagnostics](diagnostics.md).

`SetLogHandler` passes the library's log to a function of yours, for the whole process. With
`SessionOptions.HexDump` every frame is logged at `LogDebug` with target `ciplink::traffic`:

```go
_ = ciplink.SetLogHandler(ciplink.LogDebug, func(r ciplink.LogRecord) {
	log.Printf("%s %s: %s", r.Level, r.Target, r.Message)
})
defer ciplink.SetLogHandler(ciplink.LogOff, nil)
plc, _ := ciplink.NewLogix("192.0.2.10", ciplink.LogixOptions{SessionOptions: ciplink.SessionOptions{HexDump: true}})
```

See [Logging](logging.md).

## Threading model

- Drivers, adapters, trends and the tag server are safe for concurrent use. Each session driver has one request
  queue and one session thread in the library; reads queued together by several goroutines go out as one request.
- `Read` and `Write` start the request with `ciplink_read_async` / `ciplink_write_async` and wait for it with
  `ciplink_request_wait` on a goroutine of the package, so a context can end the wait (`ciplink_request_cancel`).
  Calls such as `Tags` or `PLCInfo` are plain blocking calls.
- No Go code runs on a library thread, with one exception. Subscriptions are pull subscriptions: a goroutine waits
  in `ciplink_subscription_next` and sends each batch on the channel. Connection events are copied into a small queue
  in C by the library's callback thread, and a goroutine waits on it. The log callback is the exception: it calls Go
  through a `cgo.Handle`, copies the record into a buffered channel (dropping it if 4096 are waiting) and returns at
  once; your handler runs on a goroutine of its own, in order. `ScanPort`'s callback runs on the calling goroutine's
  own thread.
- Each blocking wait holds an OS thread while it waits (cgo calls do), so thousands of outstanding reads cost
  thousands of threads; a few goroutines per driver is the intended use.
- `Close` waits for the driver's goroutines to finish and frees the native handles. Close every driver,
  subscription, adapter, trend and server you make; nothing is freed by the garbage collector.

## The native library

The package links the shared library: `libciplink.so` (Linux), `libciplink.dylib` (macOS) or `ciplink.dll`
(Windows). Its `#cgo` lines add `target/release` of this repository; anything in `CGO_LDFLAGS` (a `-L` directory,
an rpath) is added to them, so a module used from the Go module cache links the library you point it at. The
module carries its own copy of `ciplink.h` (`bindings/go/include`), kept identical to the generated one by a test.

When the package loads it compares the library's `ciplink_abi_version()` with the version it was written for
(`ciplink.ABIVersion`). On a mismatch every constructor returns a `StatusUnsupported` error
`ciplink library ABI N, Go package expects M`; take the library and the module from the same release.

## Names across languages

| C# | Go |
|---|---|
| `new LogixDriver(path, LogixOptions)`, `SlcDriver`, `CipDriver` | `NewLogix(path, LogixOptions)`, `NewSLC`, `NewCIP` |
| `ModbusDriver`, `S7PlusDriver`, `S7Driver`, `OpcUaDriver` | `NewModbus`, `NewS7Plus`, `NewS7`, `NewOPCUA` |
| `Open()`, `Close()`, `Dispose()` | `Open()`, `Disconnect()`, `Close()` |
| `Read(tags)`, `ReadAsync(tags, token)` | `Read(ctx, tags...)`, `ReadTag(ctx, tag)` |
| `Write((tag, value))`, `WriteAsync` | `Write(ctx, WriteItem{...})`, `WriteTag(ctx, tag, value)` |
| `Subscribe(tags, interval)`, `SubscribePull` | `Subscribe(tags, SubscribeOptions)` and its channel `C` |
| `ConnectionChanged` event | `ConnectionEvents()` channel |
| `Stats()`, `ResetStats()`, `ConnectionState` | `Stats()`, `ResetStats()`, `ConnectionState()` |
| `Library.SetLogCallback(f, level)` | `SetLogHandler(level, f)` |
| `Library.AbiVersion`, `Library.WrapperAbiVersion` | `LibraryABIVersion()`, `ABIVersion` |
| `CiplinkException.Status` | `*Error.Status`, `errors.Is(err, StatusComm)` |
| `Tag.Error`, `Tag.ErrorKind`, `Tag.CommKind` | `Tag.Error` (`*TagError`: `Kind`, `Comm`), `Tag.Err()` |
| `GenericMessage(Message)`, `BrowsePort`, `ScanPort` | `GenericMessage(Message)`, `BrowsePort`, `ScanPort` |
| `Trend(tags, TrendOptions)` | `Trend(tags, TrendOptions)` |
| `new Adapter(AdapterConfig)`, `new TagServer(config, ...)` | `StartAdapter(AdapterConfig)`, `StartTagServer(config, TagServerOptions)` |

The other languages' names are in [Other languages](api.md#names-across-languages).

## Testing

`go test ./...` in `bindings/go` builds `ciplink-sim` with cargo and runs every test against simulators on free
ports (Logix, SLC, Modbus TCP and RTU over TCP, classic S7, S7comm-plus and OPC UA), never against a real device.
Build the library first (`cargo build --release -p ciplink-ffi`); on Windows put `target\release` on `PATH`. CI runs
it on Linux (with `-race`) and Windows.
