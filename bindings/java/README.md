# ciplink for Java

Read and write PLC tags from Java 11 or later: Allen-Bradley Logix and SLC over EtherNet/IP, generic CIP, Modbus
TCP / RTU, Siemens S7 (classic S7comm) and S7-1500 / S7-1200 (S7comm-plus), and any OPC UA server.

This is the Java binding of [ciplink](https://github.com/RowanRama/ciplink): a thin [JNA](https://github.com/java-native-access/jna)
wrapper over the C library, so every protocol is the same Rust core the Python, C, C++ and C# bindings call. The
published jar carries the native library for Windows x64, Linux x64 and arm64, and macOS (Apple Silicon and Intel).

```xml
<dependency>
  <groupId>io.github.rowanrama</groupId>
  <artifactId>ciplink</artifactId>
  <version>X.Y.Z</version>
</dependency>
```

```java
import io.github.rowanrama.ciplink.*;

try (LogixDriver plc = new LogixDriver("192.0.2.10")) {
    plc.open();
    Tag counter = plc.read("Counter");
    System.out.println(counter.isOk() ? counter.name() + " = " + counter.value() : counter.error());
    plc.write(Map.entry("Counter", 0), Map.entry("Tank.Setpoint", 75.5));
}
```

Documentation: <https://rowanrama.github.io/ciplink/java/>

## Building and testing

```sh
cargo build --release -p ciplink-ffi     # in the repository root: target/release/ciplink.dll / libciplink.so / .dylib
cd bindings/java && mvn -B test           # JUnit 5 tests against ciplink-sim (built by the tests with cargo)
```

The tests load the library from `../../target/release` (the Maven property `ciplink.library.path`) and start the
simulators of `tools/sim` on free ports; they never contact a real device. A release build packs the native
libraries of every platform into the jar with `-Dciplink.natives=dir`, a folder laid out as JNA resource prefixes
(`win32-x86-64/ciplink.dll`, `linux-x86-64/libciplink.so`, `linux-aarch64/libciplink.so`,
`darwin-aarch64/libciplink.dylib`, `darwin-x86-64/libciplink.dylib`).

Licence: MIT. JNA is Apache-2.0 / LGPL-2.1 dual licensed (used under Apache-2.0). The bundled C library includes
[async-opcua](https://github.com/freeopcua/async-opcua) under the [Mozilla Public License 2.0](https://mozilla.org/MPL/2.0/);
its source is available from that repository and from [crates.io](https://crates.io/crates/async-opcua).
