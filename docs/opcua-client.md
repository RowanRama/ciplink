# OPC UA client

`OpcUaDriver` reads, writes, browses and subscribes to any OPC UA server over `opc.tcp`: many current PLCs (Siemens
S7-1500, Beckhoff, B&R, CODESYS-based controllers), gateways (Kepware, Ignition) and SCADA systems expose one. It runs
on the same session as the other drivers, so async calls, connection events, reconnect, keep-alive and
[stats](diagnostics.md) work as described in [Async, subscriptions and reconnect](sessions.md); subscriptions are
OPC UA monitored items, so the server reports changes instead of being polled.

All node names below are invented.

=== "Python"

    ```python
    from ciplink import OpcUaDriver

    with OpcUaDriver("opc.tcp://192.0.2.40:4840") as ua:
        print(ua.read("ns=2;s=Line1.Speed"))            # Tag(tag='ns=2;s=Line1.Speed', value=1.5, type='Double', ...)
        tags = ua.read("ns=2;s=Line1.Count", "i=2258")  # i=2258: the server's current time
        ua.write(("ns=2;s=Line1.Speed", 2.5), ("ns=2;s=Line1.Name", "Mix2"))
        for node in ua.browse():                         # the Objects folder
            print(node["node_id"], node["browse_name"], node["node_class"])
        with ua.subscribe("ns=2;s=Line1.Speed", "ns=2;s=Line1.Count", interval=0.5) as sub:
            for changes in sub:                          # each a list of Tag that changed
                print(changes)
    ```

=== "Rust"

    ```rust
    use ciplink::prelude::*;
    use ciplink::opcua::{OpcUaDriver, OpcUaOptions};
    use ciplink::session::SubscribeOptions;
    use ciplink::Value;

    let ua = OpcUaDriver::new("opc.tcp://192.0.2.40:4840", OpcUaOptions::default())?;
    ua.open()?;
    for tag in ua.read(&["ns=2;s=Line1.Speed", "ns=2;s=Line1.Count"])? {
        println!("{} = {:?} ({:?})", tag.tag, tag.value, tag.data_type);
    }
    ua.write(&[("ns=2;s=Line1.Speed", Value::LReal(2.5))])?;
    for node in ua.browse("i=85")? {
        println!("{} {} {}", node.node_id, node.browse_name, node.node_class);
    }
    let sub = ua.subscribe(&["ns=2;s=Line1.Speed"], SubscribeOptions::default())?;
    while let Some(changes) = sub.recv() {
        println!("{:?}", changes.results);
    }
    ```

=== "C#"

    ```csharp
    using Ciplink;

    using var ua = new OpcUaDriver("opc.tcp://192.0.2.40:4840", new OpcUaOptions());
    ua.Open();
    foreach (Tag tag in ua.Read("ns=2;s=Line1.Speed", "ns=2;s=Line1.Count"))
        Console.WriteLine($"{tag.Name} = {tag.Value} ({tag.DataType})");
    ua.Write(("ns=2;s=Line1.Speed", 2.5));
    foreach (var node in ua.Browse())
        Console.WriteLine($"{node!["node_id"]} {node["browse_name"]}");
    ```

=== "C++"

    ```cpp
    #include <iostream>
    #include "ciplink.hpp"

    ciplink::OpcUa ua("opc.tcp://192.0.2.40:4840");
    ua.open();
    for (const ciplink::Tag& tag : ua.read({"ns=2;s=Line1.Speed", "ns=2;s=Line1.Count"}))
        std::cout << tag.tag << " = " << ciplink::to_json(tag.value) << "\n";
    ua.write_tag("ns=2;s=Line1.Speed", 2.5);
    std::cout << ciplink::to_json(ua.browse("i=85")) << "\n";
    ```

=== "C"

    ```c
    #include <stdio.h>
    #include "ciplink.h"

    CiplinkDriver *ua = NULL;
    ciplink_opcua_new("opc.tcp://192.0.2.40:4840", "{\"security_policy\": \"None\"}", &ua);
    if (ciplink_open(ua) == CIPLINK_STATUS_OK) {
        const char *tags[] = {"ns=2;s=Line1.Speed", "ns=2;s=Line1.Count"};
        char *json = NULL;
        if (ciplink_read(ua, tags, 2, &json) == CIPLINK_STATUS_OK) {
            printf("%s\n", json);
            ciplink_string_free(json);
        }
        if (ciplink_opcua_browse(ua, "i=85", &json) == CIPLINK_STATUS_OK) {
            printf("%s\n", json);
            ciplink_string_free(json);
        }
    }
    ciplink_driver_free(ua);
    ```

## Endpoint

The endpoint URL is `opc.tcp://host:port/path`; the port defaults to 4840 and the path is whatever the server
advertises (often empty, `/`, or a name such as `/OPCUA/SimulationServer`). On `open` the driver asks the server for
its endpoints (GetEndpoints), picks the one with the configured security policy and mode, and connects to it with
the host you gave (a server often advertises a host name the client cannot resolve). Then it creates and activates
a session.

## Security and identity

| Option | Python | C JSON key | C# (`OpcUaOptions`) | Default |
|---|---|---|---|---|
| Security policy | `security_policy` | `security_policy` | `SecurityPolicy` | `"None"` |
| Security mode | `security_mode` | `security_mode` | `SecurityMode` | `"None"` |
| User name and password | `username`, `password` | `username`, `password` | `Username`, `Password` | anonymous |
| Client certificate and key | `certificate_path`, `private_key_path` | `certificate_path`, `private_key_path` | `CertificatePath`, `PrivateKeyPath` | a self-signed one in `pki_dir` |
| PKI directory | `pki_dir` | `pki_dir` | `PkiDir` | per user (below) |
| Accept any server certificate (development only) | `trust_server_certs` | `trust_server_certs` | `TrustServerCerts` | false |
| Request timeout (seconds) | `timeout` | `timeout` | `Timeout` | 10 |

- **Policies**: `None`, `Basic256Sha256`, `Aes128_Sha256_RsaOaep` and `Aes256_Sha256_RsaPss`; **modes**: `None`
  (with policy `None` only), `Sign` and `SignAndEncrypt`. The server must offer the combination (the error of
  `open` says which one was asked for). The deprecated `Basic128Rsa15` and `Basic256` are not offered.
- **Client certificate**: a signed or encrypted channel needs an application instance certificate. Without
  `certificate_path` the driver makes a self-signed one (application URI `urn:ciplink:client`) in `pki_dir/own`
  and `pki_dir/private` the first time and reuses it. `certificate_path` and `private_key_path` go together (one
  without the other is an error of `open`). Most servers reject an unknown client certificate until an
  administrator trusts it, so keep `pki_dir` the same so that the certificate the server was told to trust stays
  the same.
- **PKI directory**: by default per user, so no other user of the computer can read the client key or plant a
  trusted server certificate: `%LOCALAPPDATA%\ciplink\opcua-pki` on Windows, `$XDG_DATA_HOME/ciplink/opcua-pki`
  (else `~/.local/share/ciplink/opcua-pki`) elsewhere.
- **Server certificate**: with a signed or encrypted channel the server certificate must be in `pki_dir/trusted`
  and pass the time, host name and application URI checks. The first `open` against a new server fails (a `tls`
  communication error) and leaves its certificate in `pki_dir/rejected`; after checking it (its thumbprint against
  the server's own display), move it to `pki_dir/trusted` and open again. `trust_server_certs=True` (Go
  `TrustServerCerts`, Java `trustServerCerts(true)`, Node.js `trustServerCerts`) accepts any certificate unchecked
  and copies it to `trusted/`: anyone on the path can then pose as the server, so keep it to development against a
  simulator. Security mode `None` has no certificate to check.
- **Identity**: anonymous, or user name and password (the password is encrypted with the server's certificate as
  the endpoint's user token policy asks). X.509 and issued-token identities are not offered.

## NodeId syntax

Tags are NodeId strings in the standard text form:

| Form | Example |
|---|---|
| numeric | `i=2258`, `ns=3;i=1001` |
| string | `ns=2;s=Line1.Speed` |
| GUID | `ns=2;g=09087e75-8e5e-499b-954f-f2a9603db28a` |
| opaque (base64) | `ns=2;b=M/RbKBsRVkePCePcx24oRA==` |
| namespace by URI | `nsu=urn:example:plc;s=Line1.Speed` |

`ns=0;` may be left out. A namespace index can change when the server's configuration changes; the `nsu=` form names
the namespace by its URI and is resolved through the server's namespace array (read once per session). A malformed
NodeId is that tag's `bad_request` error; an unknown one is `not_found`.

[`browse`](#browse) lists node ids in the form reads take.

## Values

Reads return the Value attribute. A good status gives the value; a bad status is the tag's error, with the status
name and code in the message (`BadNodeIdUnknown (0x80340000)`). An uncertain status gives the value **and** an
error of kind `device` naming the status and the value's source time (`UncertainLastUsableValue (0x40900000): the
value may not be current, source time 2026-12-02T10:15:00Z`), so the result is not ok: a gateway that lost its PLC
(ciplink's own tag server among them) serves the last value it read this way. Subscriptions report it the same
way, and the change back to a good value.

| OPC UA built-in type | Python | Rust `Value` | `type` of the result |
|---|---|---|---|
| Boolean | `bool` | `Bool` | `Boolean` |
| SByte, Byte | `int` | `SInt`, `USInt` | `SByte`, `Byte` |
| Int16, UInt16 | `int` | `Int`, `UInt` | `Int16`, `UInt16` |
| Int32, UInt32 | `int` | `DInt`, `UDInt` | `Int32`, `UInt32` |
| Int64, UInt64 | `int` | `LInt`, `ULInt` | `Int64`, `UInt64` |
| Float, Double | `float` | `Real`, `LReal` | `Float`, `Double` |
| String, XmlElement | `str` | `String` | `String`, `XmlElement` |
| LocalizedText | `str` (the text) | `String` | `LocalizedText` |
| QualifiedName | `str` (the name) | `String` | `QualifiedName` |
| DateTime | `str`, RFC 3339 UTC to the millisecond (`"2026-11-18T16:34:46.000Z"`) | `String` | `DateTime` |
| Guid, NodeId, ExpandedNodeId | `str` | `String` | `Guid`, `NodeId`, `ExpandedNodeId` |
| ByteString | `bytes` | `Bytes` | `ByteString` |
| StatusCode | `int` (the code) | `UDInt` | `StatusCode` |
| array of any of these | `list` | `Array` | `Int32[3]`; a matrix `Double[2,3]`, flattened |

Structures (ExtensionObject), DataValue and DiagnosticInfo values are not decoded: the tag's error says so
(`bad_request`). A node whose value is null is an error of kind `other`.

A write converts the value to the node's type, which the driver reads once per node (its DataType attribute, else,
for a node declared BaseDataType or another abstract type, the type of its current value) and remembers: integers are range checked (`bad_value` if out of range), any number
writes to Float and Double, `True`/`False` or 0/1 to Boolean, a string in RFC 3339 form to DateTime, `bytes` to
ByteString, a list to an array. A node the server refuses to write is `access` (`BadNotWritable`,
`BadUserAccessDenied`) or `bad_value` (`BadTypeMismatch`, `BadOutOfRange`).

## Browse

`browse(node)` (C `ciplink_opcua_browse`, C# `Browse`, C++ `browse`) lists the children of a node: everything it
references with a hierarchical reference (Organizes, HasComponent, HasProperty, ...), following continuation points.
Start at `i=85` (the Objects folder). Each child has `node_id`, `browse_name`, `display_name`, `node_class`
(`"Object"`, `"Variable"`, `"Method"`, ...) and, for a variable, `data_type`: the built-in type name (`"Double"`),
else the data type's browse name (`"UtcTime"`, a structure's name), with `[]` per array dimension (`"Int16[]"`).
Browsing an unknown node is a `RequestError` of kind `not_found`.

## Subscriptions

`subscribe(tags, interval, deadband)` makes one OPC UA subscription with publishing interval `interval` and a
monitored item per node, sampling at the same interval. The server sends the initial values and then only the
changes; they arrive like any subscription's ([Async, subscriptions and reconnect](sessions.md)). `deadband` (an
absolute change of a numeric value) is applied by the driver, so it works on every server. A node the server refuses
(unknown, not readable) is that tag's error. A subscription made before `open`, or while reconnecting, is created
on the server when the session is up.

The server sends a keep-alive about every second when nothing changes, so a lost connection shows quickly. It keeps
a subscription for at least 60 seconds without a client (or less, if that is its limit), so a shorter outage loses
nothing.

## Reconnect

The OPC UA library keeps the secure channel and session alive (it renews the channel and reads the server state
periodically) and reconnects on its own after a lost connection, with the backoff of `reconnect_min` and
`reconnect_max`:

1. A new secure channel, then **ActivateSession on the existing session** (session reactivation): the server keeps
   the session for the session timeout and each subscription for its lifetime (60 seconds, see above). If the
   session is gone (the server restarted, say), a new one is created.
2. The driver moves the subscriptions to the session (TransferSubscriptions). One the server no longer has (its
   lifetime ran out, or the server restarted) is created again, with a new id the driver keeps track of, and sends
   its current values.
3. Every other subscribed node is read once, so the subscriptions report good values again (they report the loss as
   a `comm` error on every tag while the link is down).
4. Notification messages the server sent on the lost connection are asked for again (Republish), found from the
   gap in the sequence numbers.

The driver's connection state and events follow the library's link, also when no request is made: the driver
reports `disconnected` and `reconnecting` as soon as the library sees the loss, a request meanwhile fails with a
`CommError`, and `connected` follows once the library is connected again. With `reconnect=False` a lost
connection stays closed until `open` is called again.

## Stats

`stats()` counts one request and one reply per OPC UA service call the driver makes (Read, Write, Browse,
CreateSubscription, ...), with their round trips; the library's own keep-alive and publish requests are not
counted, and the byte counters stay 0 (the library does not show its frames). For the same reason `hex_dump` has no
effect.

## Limits

- No method calls, events, alarms, history or node management; no structure (ExtensionObject) values.
- A read or write longer than the server's `MaxNodesPerRead` / `MaxNodesPerWrite` (read once per connection) is
  sent as several requests, so such a write is not atomic. If one of its requests gets no answer (a lost connection,
  the timeout), the writes the server already confirmed keep their results, those of the request in flight say
  "the write may have been applied", and the rest "not sent"; read them back before writing them again.
- The Rust driver is behind the `opcua` cargo feature of the `ciplink` crate (it pulls in the async-opcua library,
  MPL-2.0, and tokio); the Python package, the C library, the C++, C#, Go and Java bindings, the Node.js addon and
  `ciplink-server` ship it. Its source is at
  <https://github.com/freeopcua/async-opcua> (see [Third-party licences](index.md#third-party-licences)).
- The [hardware compatibility](hardware.md) page lists OPC UA as simulator only until a dated run on a real server.

## Testing

The simulator serves an OPC UA server with a small address space: see
[Testing with the simulator](simulator.md#opc-ua).
