# Errors

ciplink tells two kinds of failure apart:

- **A failed tag** is data in that tag's result: an error message, an error kind and, for a controller error, the
  CIP status. The other tags of the same call are unaffected. A write value that doesn't fit the tag is one, and
  so is, in Python, a value no tag takes (`None`): its tag fails with `bad_value` and the other tags are written.
- **A failed call** (no connection, a broken session, a bad argument) is an exception in Python, C# and C++, an
  `Err` in Rust and a status code in C. Python's exceptions derive from `ciplink.PycommError`; C# throws
  `CiplinkException` and C++ `ciplink::Error`, both carrying the status below.

## Error kinds

| Kind | Meaning |
|---|---|
| `not_found` | no such tag, member, element or bit |
| `bad_value` | the value doesn't fit the type (rejected locally or by the controller); on a read, a value the PLC holds that its type cannot (an S7 DTL of month 13) |
| `bad_request` | a malformed request: syntax, element count, a bit of a REAL, path size |
| `access` | the tag exists but isn't accessible: External Access, AOI local tag, keyswitch or password |
| `refused` | nothing was done and it may work later: reload backoff, a state conflict, busy |
| `table_changed` | the tag table changed during the request, so the result was discarded |
| `comm` | the request or reply was lost or couldn't be parsed |
| `device` | any other controller status |
| `other` | not classified |

In Python it's `tag.error_kind` (`ciplink.ErrorKind`, a `str` enum), in Rust `error.kind` (`ciplink::ErrorKind`),
and in C#, C++ and C the lowercase name.

## Call failures

| Failure | Python | Rust (`ciplink::Error`) | C# (`CiplinkException.Status`) | C++ (`ciplink::Error::status()`) | C (`CiplinkStatus`) |
|---|---|---|---|---|---|
| connection: refused, timed out, reset | `CommError` | `Error::Comm` | `Comm` | `CIPLINK_STATUS_COMM` | `CIPLINK_STATUS_COMM` |
| a value couldn't be encoded or decoded | `DataError` | `Error::Data` | `Data` | `CIPLINK_STATUS_DATA` | `CIPLINK_STATUS_DATA` |
| the reply couldn't be used | `ResponseError` | `Error::Response { .. }` | `Response` | `CIPLINK_STATUS_RESPONSE` | `CIPLINK_STATUS_RESPONSE` |
| the request couldn't be built | `RequestError` | `Error::Request { .. }` | `Request` | `CIPLINK_STATUS_REQUEST` | `CIPLINK_STATUS_REQUEST` |
| bad argument: a value out of range (`pdu_size=0`, `max_queue=0`, a negative `deadband`) | `ValueError` | – (the types prevent it) | `InvalidArgument` | `CIPLINK_STATUS_INVALID_ARGUMENT` | `CIPLINK_STATUS_INVALID_ARGUMENT` |
| an argument of the wrong type (a list where tag names go: `read(["a", "b"])` instead of `read("a", "b")`) | `TypeError` | – (the types prevent it) | – (the types prevent it) | – (the types prevent it) | `CIPLINK_STATUS_INVALID_ARGUMENT` |
| the driver kind doesn't support the call | – (no such method) | – (no such method) | `Unsupported` | `CIPLINK_STATUS_UNSUPPORTED` | `CIPLINK_STATUS_UNSUPPORTED` |
| a queued request was cancelled | `asyncio.CancelledError` (the cancelled task) | `Error::Comm` (kind `cancelled`) | `Cancelled` (a cancelled task) | `CIPLINK_STATUS_CANCELLED` | `CIPLINK_STATUS_CANCELLED` |

### Communication failure kinds

A communication failure also says what failed, so code can react without parsing the message:

| Comm kind | Meaning |
|---|---|
| `connect` | the connection could not be opened (host unreachable, serial port missing, connection setup failed) |
| `refused` | the target refused the connection or the session |
| `dns` | the host name did not resolve to an IPv4 address |
| `timeout` | no reply in time |
| `lost` | the link was broken or closed by the peer |
| `not_connected` | there is no connection: never opened, or the session is gone |
| `reconnecting` | the link is down and reconnecting in the background |
| `closed` | the driver was closed before the request ran |
| `tls` | TLS setup, handshake or certificate fingerprint failure (S7comm-plus), or an OPC UA secure-channel, security or certificate failure |
| `protocol` | a malformed, truncated or unexpected frame |
| `queue_full` | the request queue was full (`max_queue`) |
| `deadline` | the request waited longer than `request_deadline` in the queue |
| `cancelled` | the request was cancelled while it waited in the queue, and never sent |
| `internal` | a failure inside the library |
| `other` | not classified |

It is on the failed call's error in Python (`CommError.comm_kind`) and Rust (`Error::Comm { kind, .. }`,
`error.comm_kind()`), and on a tag error of kind `comm` when the driver knows it: Python `TagError.comm`, Rust
`TagError::comm`, the `comm` key of a C tag result's `error` object, C++ `TagError::comm`, C# `Tag.CommKind`.
Connection events carry the kind of the failure that lost the link: Python `ConnectionEvent.comm`, the `comm` key of
the C event JSON, C++ `ConnectionEvent::comm`, C# `ConnectionEventArgs.CommKind`. The messages are unchanged.

In C, C++ and C# only tag errors and connection events carry the kind: a call that fails (`CIPLINK_STATUS_COMM`,
`ciplink::Error`, `CiplinkException`) reports its message and status only.

In C, `ciplink_last_error(handle)` returns the message of the handle's latest failure, and `ciplink_last_error(NULL)`
the calling thread's latest failure (use it after a constructor, a handle-less call, or with a handle shared by
threads). Free the message with `ciplink_string_free`.

After a connection failure the driver has dropped its connection; open it again to reconnect. Failed requests are
not replayed.

A Modbus exception is a tag error whose status is the exception code (02 illegal data address is `not_found`);
see [Modbus: Errors](modbus.md#errors) for the table.

## CIP status codes

A controller error carries the CIP general status (`status`) and the first extended status word (`ext`). Common
general statuses:

| Status | Meaning |
|---|---|
| 0x04 | path segment error (often: tag not found) |
| 0x05 | path destination unknown |
| 0x06 | partial transfer (the driver continues with fragments) |
| 0x08 | service not supported |
| 0x0F | privilege violation |
| 0x10 | device state conflict (e.g. the keyswitch) |
| 0x13 | not enough data |
| 0x1E | embedded service error (one service of a multiple service packet failed) |
| 0xFF | general error; see `ext` (e.g. 0x2105 out of range, 0x2107 type mismatch) |
