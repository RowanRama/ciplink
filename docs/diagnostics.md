# Connection diagnostics

Every driver with a session (Logix, SLC, Modbus, classic S7, S7comm-plus and OPC UA) keeps counters of its connection: what it sent and
received, how long replies took, what failed, how often it reconnected and what is waiting in its queue. Ask for
them with `stats()`. It never waits for I/O, so you can call it from a health check or a status page while a request
or a reconnect is in flight. The plain CIP driver has no session and no stats.

The counters cost a few relaxed atomic adds per frame and no locks, so they are always on. `reset_stats()` zeroes them and forgets
the last error and reconnect cause; the connection state and the queue stay as they are.

The examples below are Python, Rust, C#, C++ and C. Go, Java and Node.js have the same counters: see
[Go](go.md#diagnostics-and-logging), [Java](java.md#diagnostics-and-logging) and [Node.js](node.md#diagnostics).

## What each field means

Frame counters count what went over the wire, one per request frame: a CIP encapsulation frame, a Modbus ADU, a classic S7
PDU or an S7comm-plus PDU. The driver's own frames count too: Register Session, Forward Open, the tag list upload and the
keep-alive. Call counters count your requests as the session ran them. Reads of several callers that went out as one
read count once.

| Field | Meaning |
|---|---|
| `state` | `closed`, `connected` or `reconnecting`, as `connection_state` |
| `state_seconds` | how long the link has been in that state |
| `requests` | request frames sent |
| `replies` | reply frames received |
| `errors` | requests that failed as a whole: an error returned to the caller, a failed keep-alive or `open()`. A per-tag error inside a good reply does not count. Modbus: a request that failed on the wire (timeout, bad CRC, bad frame) comes back as per-tag errors, so it shows in `timeouts`, `crc_errors` and `bad_frames`, not in `errors` or `last_error` |
| `timeouts` | request frames that got no reply within the socket timeout |
| `rejected` | requests failed without being sent: the queue was full (`max_queue`), they waited past `request_deadline`, they were made while the driver was reconnecting or closing, or on its session thread |
| `reconnects` | background reconnects that succeeded |
| `last_reconnect_cause` | the error that lost the link the last time; none if it was never lost |
| `last_error` | the error of the last failed request (see `errors`); none if none failed |
| `last_error_time` | when it failed, in seconds since 1970 UTC (a `DateTimeOffset` in C#) |
| `rtt_last`, `rtt_avg`, `rtt_max` | round trip of one request frame, from sending it to receiving its reply, in seconds: the last one, the mean and the longest. None before the first reply. A read split into several packets has one round trip per packet |
| `queue_depth` | requests waiting in the queue now, subscription polls included, not counting the one in flight |
| `oldest_queued` | how long the oldest of them has waited, in seconds; none with an empty queue |
| `bytes_sent`, `bytes_received` | bytes of the frames sent and received. S7comm-plus counts the PDUs inside TLS. OPC UA: 0, the library does not expose its frames |
| `crc_errors` | Modbus RTU replies with a bad CRC. 0 for other drivers |
| `bad_frames` | Modbus replies that were malformed or short (part of a reply, then silence: also a timeout), came from the wrong unit or function, or did not answer the request (a Modbus TCP reply with another transaction id; it is not counted in `replies`); classic S7 replies that were malformed or carried the wrong PDU reference. 0 for other drivers |

A few patterns to read them by:

- `timeouts` going up with `replies` steady: the device or a gateway in between stops answering. Over Modbus RTU a
  silent unit costs one socket timeout per request.
- `crc_errors` or `bad_frames` going up on an RTU line: noise, a wrong baud rate or parity, or two masters on one bus.
- `rtt_max` far above `rtt_avg`: the controller is busy now and then, or the network drops packets.
- `oldest_queued` growing: callers ask faster than the link answers. Set `max_queue` or `request_deadline`
  ([Async, subscriptions and reconnect](sessions.md#queue-limit-and-request-deadline)) to fail fast instead.
- `reconnects` going up: the link drops. `last_reconnect_cause` says why.

## Reading them

=== "Python"

    `stats()` returns a dict with the keys of the table. Times are seconds as `float`, `None` when there is nothing
    to report yet.

    ```python
    from ciplink import LogixDriver

    with LogixDriver("192.0.2.10") as plc:
        plc.read("Counter")
        s = plc.stats()
        print(s["state"], s["requests"], s["errors"], s["rtt_avg"])
        if s["last_error"]:
            print("last error:", s["last_error"])
        plc.reset_stats()
    ```

=== "Rust"

    `stats()` returns a `ciplink::session::SessionStats`. Times are `Duration`s, `last_error_time` a `SystemTime`.

    ```rust
    use ciplink::prelude::*; // the Driver and Cip traits
    let s = plc.stats();
    println!("{:?} {} requests, {} errors, avg {:?}", s.state, s.requests, s.errors, s.rtt_avg);
    plc.reset_stats();
    ```

=== "C#"

    `Stats()` returns a `SessionStats` record: `State`, `StateDuration`, `Requests`, `Replies`, `Errors`, `Timeouts`,
    `Rejected`, `Reconnects`, `LastReconnectCause`, `LastError`, `LastErrorTime`, `RttLast`, `RttAvg`, `RttMax`,
    `QueueDepth`, `OldestQueued`, `BytesSent`, `BytesReceived`, `CrcErrors`, `BadFrames`. Times are `TimeSpan?`.
    A `CipDriver` throws `CiplinkException` with status `Unsupported`.

    ```csharp
    SessionStats s = plc.Stats();
    Console.WriteLine($"{s.State}: {s.Requests} requests, {s.Errors} errors, avg {s.RttAvg}");
    plc.ResetStats();
    ```

=== "C++"

    `stats()` returns a `ciplink::SessionStats` with the fields of the table. Times are seconds, the optional ones
    `std::optional<double>`. A `ciplink::Cip` throws with status `Unsupported`.

    ```cpp
    ciplink::SessionStats s = plc.stats();
    std::cout << s.requests << " requests, " << s.errors << " errors\n";
    if (s.rtt_avg) std::cout << "avg " << *s.rtt_avg << " s\n";
    plc.reset_stats();
    ```

=== "C"

    `ciplink_stats(handle, &json)` returns the table as a JSON object (free it with `ciplink_string_free`).
    `ciplink_reset_stats(handle)` zeroes it. Both return `CIPLINK_STATUS_UNSUPPORTED` for a plain CIP driver.

    ```json
    {"state": "connected", "state_seconds": 12.5, "requests": 41, "replies": 41, "errors": 0, "timeouts": 0,
     "rejected": 0, "reconnects": 0, "last_reconnect_cause": null, "last_error": null, "last_error_time": null,
     "rtt_last": 0.0021, "rtt_avg": 0.0018, "rtt_max": 0.0093, "queue_depth": 0, "oldest_queued": null,
     "bytes_sent": 2310, "bytes_received": 18822, "crc_errors": 0, "bad_frames": 0}
    ```

The tag server shows these counters for each PLC it polls, with its own poll counters, in `GET /stats`,
`GET /metrics` (Prometheus) and a status page: see [The tag server](server.md#diagnostics).

## Traffic hex dump

To see the bytes themselves, turn on the hex dump. It is off by default. When on, the driver logs every request and
reply frame as hex at debug level, with the endpoint, through the same log as everything else
([Logging](logging.md)):

```text
192.0.2.10:44818 >>> 6f 00 16 00 0b 92 01 00 00 00 00 00 5f 70 79 63 6f 6d 6d 5f ...
192.0.2.10:44818 <<< 6f 00 18 00 0b 92 01 00 00 00 00 00 5f 70 79 63 6f 6d 6d 5f ...
```

| Python | C, C++ (options JSON) | C# | Rust (`SessionOptions`) |
|---|---|---|---|
| `hex_dump=True` | `"hex_dump": true` | `HexDump = true` | `hex_dump: true` |

=== "Python"

    The lines go to the `ciplink.traffic` logger. The driver logs at the level of the `ciplink` logger, so set that
    one to `DEBUG`:

    ```python
    import logging
    from ciplink import LogixDriver

    logging.basicConfig()
    logging.getLogger("ciplink").setLevel(logging.DEBUG)
    with LogixDriver("192.0.2.10", hex_dump=True) as plc:
        plc.read("Counter")
    ```

=== "Rust"

    The lines use the log target `ciplink::traffic`:

    ```bash
    RUST_LOG=ciplink::traffic=debug my_program
    ```

=== "C#"

    Set a log callback at level `Debug` and keep the lines whose target is `ciplink::traffic`:

    ```csharp
    Library.SetLogCallback((level, target, message) =>
    {
        if (target == "ciplink::traffic") Console.WriteLine(message);
    }, CiplinkLogLevel.Debug);
    using var plc = new LogixDriver("192.0.2.10", new LogixOptions { HexDump = true });
    plc.Open();
    plc.Read("Counter");
    Library.SetLogCallback(null);   // off again
    ```

=== "C++"

    ```cpp
    ciplink::set_log_callback([](CiplinkLogLevel, const std::string& target, const std::string& message) {
        if (target == "ciplink::traffic") std::cerr << message << "\n";
    }, CIPLINK_LOG_LEVEL_DEBUG);
    ciplink::Logix plc("192.0.2.10", R"({"hex_dump": true})");
    ```

=== "C"

    ```c
    static void on_log(void *user, CiplinkLogLevel level, const char *target, const char *message) {
        if (strcmp(target, "ciplink::traffic") == 0) fprintf(stderr, "%s\n", message);
    }

    ciplink_set_log_callback(on_log, NULL, CIPLINK_LOG_LEVEL_DEBUG);
    ```

    The callback runs on the library thread that logs, possibly on several at once. See
    [Logging](logging.md).

S7comm-plus is encrypted with TLS, so its dump shows the PDUs inside TLS, not the bytes on the wire. A dump shows
everything the driver sends and receives, so keep it to troubleshooting sessions and check it before you share it.
