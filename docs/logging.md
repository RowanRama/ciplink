# Logging

The driver core logs connections, sessions, Forward Opens, tag list uploads and every generic message, and at its
most verbose level the bytes of every packet sent and received. A verbose log is the most useful thing to attach to
a bug report.

The examples below are Python, Rust, C#, C++ and C. For Go, Java and Node.js see
[Go](go.md#diagnostics-and-logging), [Java](java.md#diagnostics-and-logging) and [Node.js](node.md#diagnostics).

=== "Python"

    The records go to Python's standard `logging`, under the same logger names as the Python driver's
    (`ciplink.cip_driver.CIPDriver`, `ciplink.logix_driver.LogixDriver` ...), and the other drivers' under
    `ciplink.<module>`: `ciplink.s7plus`, `ciplink.s7`, `ciplink.modbus`, `ciplink.opcua`, `ciplink.session`.
    `configure_default_logger` sets up the `ciplink` logger (pass `logger=""` to configure the root logger
    instead):

    ```python
    from ciplink.logger import configure_default_logger, LOG_VERBOSE

    configure_default_logger(filename="ciplink.log")                     # INFO, to the console and a file
    configure_default_logger(level=LOG_VERBOSE, filename="ciplink.log")  # also every packet
    ```

    ```text
    2026-10-26 14:37:41,389 [DEBUG] ciplink.cip_driver.CIPDriver.open(): Opening connection to 192.0.2.10
    2026-10-26 14:37:41,398 [INFO] ciplink.cip_driver.CIPDriver.open(): Session=184719106 has been registered.
    2026-10-26 14:37:41,398 [INFO] ciplink.logix_driver.LogixDriver.open(): Initializing driver...
    ```

    The libraries the core uses log under their own names, which only pass warnings unless you turn them on:
    `ciplink.tls` for the TLS library of S7comm-plus (at DEBUG it logs every handshake message and the PLC's
    certificate chain) and `ciplink.deps` for the others. The `ciplink` logger has to be at that level too:

    ```python
    logging.getLogger("ciplink.tls").setLevel(logging.DEBUG)
    ```

=== "Rust"

    The core logs through the [`log`](https://docs.rs/log) facade and never installs a logger itself. Add one, such
    as `env_logger`:

    ```rust
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("ciplink=info")).init();
    ```

    `RUST_LOG=ciplink=trace` includes every packet.

=== "C#"

    `Library.SetLogCallback(callback, level)` passes every record at `level` or more severe to your callback, with
    its level, its target (the Rust module, such as `ciplink::session`) and its message. `null` turns it off. The
    setting is for the whole process:

    ```csharp
    Library.SetLogCallback((level, target, message) => Console.WriteLine($"[{level}] {target}: {message}"),
        CiplinkLogLevel.Info);
    ```

=== "C++"

    `ciplink::set_log_callback(f, level)` does the same; an empty function turns it off:

    ```cpp
    ciplink::set_log_callback([](CiplinkLogLevel level, const std::string& target, const std::string& message) {
        std::cerr << "[" << int(level) << "] " << target << ": " << message << "\n";
    }, CIPLINK_LOG_LEVEL_INFO);
    ```

=== "C"

    `ciplink_set_log_callback(callback, user, level)` passes each record to `callback(user, level, target,
    message)`; the strings are valid only during the call. A NULL callback turns it off:

    ```c
    static void on_log(void *user, CiplinkLogLevel level, const char *target, const char *message) {
        fprintf(stderr, "[%d] %s: %s\n", (int)level, target, message);
    }

    ciplink_set_log_callback(on_log, NULL, CIPLINK_LOG_LEVEL_INFO);
    ```

In C, C++ and C# the callback runs on the library thread that logs (a driver's session thread, its callback thread,
or yours), possibly on several threads at once and sometimes while the library holds a driver's lock, so make it
thread-safe and quick, and never call into the library from it: neither set the log callback nor call a driver,
which can deadlock. Copy the record and hand it to another thread for anything more. Once the call that replaces or removes it returns, the old callback is not running and won't run again. The
levels are `Off`, `Error`, `Warn`, `Info`, `Debug` and `Trace` (0 to 5). If the program also contains a Rust logger of
its own (a Rust host linking the static library), setting a callback fails with `Unsupported`.

Every binding sends the same requests in the same order, so a log taken from Python shows what a C# or C program
sends too.

For the frames of one driver as hex, with its endpoint, without turning on the verbose level for everything, use
the `hex_dump` option: see [Connection diagnostics](diagnostics.md#traffic-hex-dump).
