# Java

The Java binding (`io.github.rowanrama:ciplink`, package `io.github.rowanrama.ciplink`) is a thin
[JNA](https://github.com/java-native-access/jna) wrapper over the [C library](api.md#using-the-c-library), so every
driver is the same Rust core the Python, C, C++ and C# bindings call, byte for byte on the wire. It runs on Java 11
or later and has one dependency, JNA.

Every guide in this wiki applies: the options, tag names, values and errors are the same. This page shows how they
look in Java.

## Getting started

```xml
<dependency>
  <groupId>io.github.rowanrama</groupId>
  <artifactId>ciplink</artifactId>
  <version>X.Y.Z</version>
</dependency>
```

Gradle: `implementation("io.github.rowanrama:ciplink:X.Y.Z")`, where X.Y.Z is a release's version (see
[Releases](releases.md); Java is new after 0.3.7). The jar carries the native library for Windows x64,
Linux x64 and arm64, and macOS (Apple Silicon and Intel), so there is nothing else to install.

```java
import io.github.rowanrama.ciplink.*;
import java.util.List;
import java.util.Map;

try (LogixDriver plc = new LogixDriver("192.0.2.10")) {   // IP, IP/slot, or a route such as 192.0.2.10/bp/2
    plc.open();
    Tag counter = plc.read("Counter");
    System.out.println(counter.isOk() ? counter.name() + " = " + counter.value() : counter.error());

    for (Tag tag : plc.read("Tank.Level", "Recipe{10}", "Motor.Running")) {
        System.out.println(tag);                         // Tank.Level = 52.3 (REAL)
    }
    plc.write("Counter", 0);
    plc.write(Map.entry("Tank.Setpoint", 75.5), Map.entry("Motor.Start", true));
}
```

Every driver is `AutoCloseable`: `close()` closes the link and frees the native driver, so use try-with-resources.
`disconnect()` only closes the link, and `open()` opens it again.

## Values and results

A read or write returns one `Tag` per requested tag, in order. A failure on one tag is data, not an exception:
`isOk()` is false and `error()` is a `TagError` with the message, its `ErrorKind` (`NOT_FOUND`, `BAD_VALUE`,
`ACCESS`, `COMM`, ...), the CIP status codes, and for a comm failure its `CommKind` (`TIMEOUT`, `LOST`,
`QUEUE_FULL`, ...). See [Values and results](values.md).

| PLC type | Java value of `Tag.value()` | Written from |
|---|---|---|
| BOOL | `Boolean` | `Boolean` |
| Integers | `Long` (`BigInteger` above `Long.MAX_VALUE`) | any `Byte`, `Short`, `Integer`, `Long`, `BigInteger` |
| REAL, LREAL | `Double` | `Float`, `Double`, `BigDecimal` (a whole `2.0` stays a float) |
| STRING | `String` | `String`, `Character` |
| Raw bytes | `byte[]` | `byte[]` |
| Arrays | `List<Object>` | a `List`, any `Iterable` or array (`int[]`, `double[]`, `Object[]`) |
| Structures | `Map<String, Object>`, members in order | a `Map` of member names (use a `LinkedHashMap` to keep the order) |

`longValue()`, `doubleValue()`, `booleanValue()`, `stringValue()`, `listValue()` and `mapValue()` cast the value
and throw `IllegalStateException` when the tag failed. Dictionaries the drivers return (`tags()`, `info()`,
`getIdentity()`, ...) are `Map<String, Object>` and `List<Object>` of the same value types.

## Drivers

Each driver takes its path and an options object whose setters chain; an option left unset keeps the driver's
default. The options are those of the [C ABI](api.md#using-the-c-library), with Java names.

=== "Logix"

    ```java
    LogixOptions options = new LogixOptions().socketTimeout(Duration.ofSeconds(3)).initProgramTags(false);
    try (LogixDriver plc = new LogixDriver("192.0.2.10/0", options)) {
        plc.open();
        Map<String, Object> udt = plc.read("Recipe").mapValue();
        plc.write("Recipe.Speed", 12.5);
        List<Object> program = plc.tagList("MainProgram", false, null);
        Tag clock = plc.getPlcTime();                    // value: an Instant
        Tag description = plc.getTagDescription("Counter");
    }
    ```

=== "SLC / MicroLogix"

    ```java
    try (SlcDriver slc = new SlcDriver("192.0.2.11")) {
        slc.open();
        long n = slc.read("N7:0").longValue();
        slc.write("F8:1", 2.5);
        Map<String, Object> files = slc.getFileDirectory();
    }
    ```

=== "Generic CIP"

    ```java
    try (CipDriver cip = new CipDriver("192.0.2.12")) {
        cip.open();
        Tag code = cip.genericMessage(new CipMessage(0x0E, 1, 1).attribute(3).connected(false));
        byte[] reply = (byte[]) code.value();
        List<Object> slots = cip.browsePort("", 1);      // like RSWho: the backplane's modules
    }
    Map<String, Object> identity = CipDriver.listIdentity("192.0.2.12");
    ```

=== "Modbus"

    ```java
    ModbusOptions options = new ModbusOptions().mapFile("pump_skid.csv");
    try (ModbusDriver mb = new ModbusDriver("tcp://192.0.2.20?unit=1", options)) {   // or rtu://COM3?baud=19200
        mb.open();
        List<Tag> r = mb.read("Pump1_Speed", "hr100:float32", "co5");
        mb.write("Pump1_Speed", 1450.0);
        byte[] reply = mb.sendPdu(new byte[] {3, 0, 0, 0, 1});
    }
    ```

=== "S7-1500 (S7comm-plus)"

    ```java
    S7PlusOptions options = new S7PlusOptions().tlsFingerprint("AB:CD:...");   // optional certificate pin
    try (S7PlusDriver plc = new S7PlusDriver("192.0.2.30", options)) {
        plc.open();
        double speed = plc.read("Line1.Conveyor.Speed").doubleValue();
        plc.write("Line1.Count", 42);
        Map<String, Object> tags = plc.tags();
    }
    ```

=== "S7 (classic)"

    ```java
    try (S7Driver plc = new S7Driver("192.0.2.31", new S7Options().rack(0).slot(2))) {
        plc.open();
        List<Tag> r = plc.read("DB1.DBD0:REAL", "MW10", "I0.1");
        plc.write("DB1.DBW2:INT", -300);
        int pdu = plc.getPduSize();
    }
    ```

=== "OPC UA"

    ```java
    OpcUaOptions options = new OpcUaOptions().securityPolicy("Basic256Sha256").securityMode("SignAndEncrypt")
        .user("operator", "secret");
    try (OpcUaDriver ua = new OpcUaDriver("opc.tcp://192.0.2.40:4840", options)) {
        ua.open();
        Tag speed = ua.read("ns=2;s=Line1.Speed");       // dataType() "Double"
        ua.write("ns=2;s=Line1.Count", 41);
        List<Object> children = ua.browse("ns=2;s=Line1");
    }
    ```

=== "Adapter"

    ```java
    AdapterConfig config = new AdapterConfig().input(100, 8).output(150, 4).productName("Station")
        .appName("Station");
    try (Adapter adapter = new Adapter(config)) {        // ciplink as an EtherNet/IP I/O device
        adapter.setInput(100, new byte[] {1, 2});
        Map<String, Object> event = adapter.nextEvent(Duration.ofSeconds(1));   // null if none came
        Adapter.Output out = adapter.output(150);
    }
    ```

`LogixDriver.trend(...)` starts a [controller-side trend](trends.md), and `TagServer` runs the
[tag server](server.md) in the process. A CIP call on a driver that has none (a Modbus generic message) cannot be
written: the CIP calls are on `AbstractCipDriver`, the base of `LogixDriver`, `SlcDriver` and `CipDriver`.

## Async calls and subscriptions

`readAsync` and `writeAsync` queue a request and return a `CompletableFuture<List<Tag>>` at once, without a thread
waiting; reads queued together, by any thread, go out as one read, and writes run in the order queued.
`cancel(true)` on the future while the request still waits in the driver's queue takes it back: it is never sent
(a request already sent finishes, and its result is dropped).

```java
CompletableFuture<List<Tag>> read = plc.readAsync("Counter", "Tank.Level");
CompletableFuture<List<Tag>> write = plc.writeAsync("Setpoint", 75.5);
read.thenAccept(tags -> System.out.println(tags));
write.cancel(true);                                     // never sent if it was still queued
```

`subscribe` reads tags every interval and delivers the ones whose value or error changed, the first batch with
every tag. A subscription has a daemon thread of its own that takes the batches from the library
(`ciplink_subscription_next`) and calls its listeners; it is also a `java.util.concurrent.Flow.Publisher`, whose
subscribers get the latest result of every tag first, then the changes. Close it to unsubscribe;
`disconnect()` and `close()` of the driver end it (Flow subscribers get `onComplete`). A subscription, like a pending
async request, keeps its driver reachable, so the garbage collector never frees a driver under it.

```java
try (Subscription sub = plc.subscribe(List.of("Counter", "Tank.Level"), Duration.ofMillis(500),
        batch -> batch.tags().forEach(t -> System.out.println(t)))) {
    sub.subscribe(mySubscriber);                        // any Flow.Subscriber<SubscriptionBatch>
    ...
}
```

A slow listener never makes memory grow: the library keeps the latest result of each tag and counts the changes it
replaced in `SubscriptionBatch.dropped()`; a Flow subscriber without demand has its changes merged the same way.
`subscribePull` gives a `PullSubscription` without a thread, read with `next(timeout)`. A deadband
(`subscribe(tags, interval, 0.5, listener)`) drops numeric changes smaller than it. See
[Async, subscriptions and reconnect](sessions.md).

## Connection events and reconnect

A driver reconnects by itself after an open link is lost (options `reconnect`, `reconnectMin`, `reconnectMax`).
Requests made while it reconnects fail at once. Listeners hear each change:

```java
plc.addConnectionListener(e -> System.out.println(e));  // connected, disconnected: <why>, reconnecting (attempt 1, ...)
ConnectionState state = plc.getConnectionState();        // CLOSED, CONNECTED or RECONNECTING
```

`ConnectionEvent` has `type()`, `error()`, `commKind()`, `attempt()` and `delay()`. `maxQueue(n)` fails a request
beyond `n` waiting ones at once, and `requestDeadline(d)` fails one that waited longer than `d` without sending it.

## Errors

A whole call that fails throws an unchecked `CiplinkException`; its subclass and `status()` say what kind of
failure it was, as the C ABI's status does. See [Errors](errors.md).

| Exception | `status()` | When |
|---|---|---|
| `CommException` | `COMM`, `TIMEOUT`, `CANCELLED` | refused or lost connection, timeout, queue full, deadline, reconnecting, closed |
| `DataException` | `DATA` | a value that cannot be encoded, a reply that cannot be decoded |
| `ResponseException` | `RESPONSE` | the device answered with an error (a Modbus exception) |
| `RequestException` | `REQUEST` | the request could not be built (bad credentials, an option out of range, an unknown S7 symbol) |
| `InvalidArgumentException` | `INVALID_ARGUMENT` | malformed options or path, a call on a stopped adapter |
| `UnsupportedException` | `UNSUPPORTED` | the driver kind has no such call; also a native library of another ABI version |
| `CiplinkException` | `PANIC` | a bug in the library (the driver stays usable) |

```java
try {
    plc.open();
} catch (CommException e) {
    System.err.println("cannot connect: " + e.getMessage());
}
```

A failed async call completes its future exceptionally with the same exceptions. Calls on a closed driver throw
`IllegalStateException`. A whole-call failure carries the status and message the C ABI gives; the `CommKind` of a
failure is on per-tag errors and connection events.

## Diagnostics and logging

`stats()` returns `SessionStats`: requests, replies, errors, timeouts, reconnects, round trips, the queue and the
last error ([Connection diagnostics](diagnostics.md)). `resetStats()` zeroes it.

`Ciplink.setLogListener(listener, level)` passes the library's log to Java, for the whole process. With the
driver option `hexDump(true)` every frame is logged at `DEBUG` with target `ciplink::traffic`
([Logging](logging.md)):

```java
Ciplink.setLogListener((level, target, message) -> System.out.println(level + " " + target + " " + message),
    LogLevel.DEBUG);
LogixDriver plc = new LogixDriver("192.0.2.10", new LogixOptions().hexDump(true));
```

The listener runs on the library thread that logs, sometimes while it holds a driver's lock: keep it short and
thread-safe, and do not call the library from it. The binding keeps the listener (and the native callback) strongly
referenced until it is replaced; `setLogListener(null, LogLevel.OFF)` turns logging off.

## Threading model

- Drivers are thread-safe: one instance can serve any number of threads. Each driver queues every call for its own
  session thread, which does all the I/O.
- `close()` is safe while other threads are in calls: it closes the link at once, and frees the native driver when
  the last call returns. A driver that was never closed is freed when it is garbage collected.
- Connection listeners run on the driver's callback thread, one at a time; they may call the driver, but must not
  block for long (the driver's other callbacks wait).
- Async results complete their futures on the common `ForkJoinPool`, never on the callback thread, so dependent
  stages cannot hold the driver up.
- Subscription listeners run on the subscription's own daemon thread, one batch at a time. A listener may call
  the driver, close any subscription or disconnect the driver; a close from a listener does not wait for threads.
- A Flow subscriber's signals come one at a time and never under a lock: on the subscription's thread, or on the
  thread that calls `subscribe` or `request` while changes are pending. A slow subscriber on another thread never
  holds up the listeners.
- An exception a listener or Flow subscriber throws is logged through `System.Logger` and dropped (a Flow subscriber
  is then cancelled).
- A subscription or a pending async request keeps its driver reachable: a driver is only freed by the garbage
  collector once neither is left.

## How the native library is found

The first call loads `ciplink.dll` / `libciplink.so` / `libciplink.dylib` with JNA, looking in order at:

1. the system property `ciplink.library.path`: a directory, or the library file itself;
2. JNA's `jna.library.path`, then the system's library path (`PATH`, `LD_LIBRARY_PATH`, ...);
3. the jar's own resources, under JNA's platform prefixes: `win32-x86-64/`, `linux-x86-64/`, `linux-aarch64/`,
   `darwin-aarch64/` and `darwin-x86-64/`, extracted to a temporary file by JNA.

The published jar is built by the release workflow with the libraries of every platform in those folders (Maven
property `ciplink.natives`). To use your own build, point `-Dciplink.library.path=` at it. The first driver checks
that the loaded library has the C ABI version the wrapper was written for (`Ciplink.WRAPPER_ABI_VERSION`, compared
with `Ciplink.abiVersion()`) and throws `UnsupportedException` "ciplink native library ABI N, wrapper expects M" on a
mismatch.

## Building and testing

```sh
cargo build --release -p ciplink-ffi        # the native library, in target/release
cd bindings/java && mvn -B test              # JUnit 5 against ciplink-sim
```

The tests start the [simulators](simulator.md) of `tools/sim` (Logix, SLC, Modbus TCP and RTU over TCP, classic S7,
S7comm-plus, OPC UA) on free ports, as the C# tests do, and never contact a real device.

JSON from the C ABI is read and written by a small parser in the binding (`Json.java`) to keep JNA the only
runtime dependency. Jackson's streaming `jackson-core` would also work (it keeps member order and tells integers from
floats); the binding's parser does the same for the shapes the C ABI returns, plain JSON plus the `$bytes` and
`$float` objects.
