# Tag server architecture: the TagService and its sinks

This page is for the engineers who work on `crates/ciplink-server`. It is not part of the published wiki
(`mkdocs.yml` excludes `docs/dev/`). The user guide is [The tag server](../server.md).

## The boundary

```text
 northbound protocols                 protocol-neutral                    southbound
 ┌──────────────┐  Msg::Call      ┌──────────────────────┐  set_tier    ┌────────────┐
 │ ws.rs        │ ─────────────▶  │ tagservice.rs        │ ───────────▶ │ worker.rs  │ one thread per PLC
 │ (WebSocket)  │                 │ TagService           │  write       │ PlcWorker  │ ──▶ plc.rs drivers
 │ Outbox: Sink │ ◀─────────────  │ (one task, no locks) │ ◀─────────── │            │
 └──────────────┘  Sink calls     └──────────────────────┘  Msg::Worker └────────────┘
   opcua.rs, mqtt.rs                pages.rs  audit.rs                     planner.rs
```

A northbound protocol never touches the workers, the rules or the counters' bookkeeping. It talks to the
service in two ways:

- **Into the service**: messages on the service task's channel (`tagservice::Msg`). `Msg::Open(id, token, sink)`
  registers a client, `Msg::Close(id)` drops it (its pressed buttons are released), and `Msg::Call(f)` runs any
  closure on the service. `tagservice::ask(&tx, f).await` is a `Call` with a reply, for request/response
  protocols. Client ids come from one counter (`AppState::next_id`) so they are unique across protocols.
- **Out of the service**: the client's `Sink`, called on the service task (queue, never block): `values` (latest
  entries by the client's names), `info` (names new to the client or changed), `status` (every PLC's state),
  `meta` (a tag table reload) and `write_done` (a write made with a `reply_to`).

## What the TagService does

| Call | What it does |
|---|---|
| `qualify(name)` | `plc/tag` or a tag of the only PLC, indexes canonical, a bit alias as its bit: a `Qualified { qname, sent }` |
| `subscribe(id, key, names, tier, page)` | subscribes names under the protocol's key (replaces that key's subscription), or a page's learned tags; sends info and the cached values; a tier-1 subscription with a page teaches the page |
| `unsubscribe(id, key)` | drops it; the workers' tiers follow the reference counts |
| `write(id, reply_to, name, value, momentary)` | checks (token patterns, writable, min/max, element counts, arrays, BOOL for momentary, max writes queued), queues to the worker, audits, and answers through `write_done` |
| `refuse(...)` | a write the protocol itself finds malformed: counted, audited and answered like the service's own checks |
| `hold(id, name)` | refreshes a pressed button's watchdog |
| `catalog(plc)`, `describe(token, qname, sent)`, `value(qname)`, `states()` | browse the tags and types, a tag's info for a token, the cached value, connection states |

Momentary buttons (watchdogs, releases on disconnect and timeout, owed releases written again on connect), page
learning (`pages.rs`, saved to `pages_file` at most every 2 s) and the audit log (`audit.rs`, its own thread)
are inside the service, so every protocol gets them.

## Types

- `QName { plc, tag }` (`tagpath.rs`): a qualified name. `QName::split` is the one place a `plc/tag` string is
  split (the config's `qualify` and the pages file use it).
- `tagpath::segments` is the one tag-path parser: the planner's strict tokenizer, the tag settings and the test
  driver all build on it. The `--mock` driver keeps its own parser because it emulates ciplink's error kinds (it shares `program_split`).
- `kinds.rs`: `PlcState`, `Quality` and `WriteErrorKind` (a write's error kind: ciplink's kinds plus `not_allowed`,
  `not_writable`, `out_of_range`, `busy`). They serialize to the same lowercase strings as before.
- `Update`: a changed cache entry serialized at most once (`OnceLock`), however many clients get it.
- `TagInfo`: the info record; `to_json` is the WebSocket protocol's `info` entry.

## The WebSocket protocol as a sink

`ws.rs` holds everything WebSocket: the upgrade and the connection task (hello, pings, idle and send timeouts,
the in-flight limits), the JSON request parser (`handle`, run on the service through `Msg::Call`) and the
`Outbox`, the connection's `Sink`, which queues control messages in order and coalesces values into one `values`
message. Its JSON is unchanged; the server tests and the binding tests that start a server are the check.

## The MQTT publisher as a sink

`mqtt.rs` is the second protocol: one client of the service (its id from `next_id`, the token named by
`write_token` or one with no write patterns) that subscribes the `[mqtt]` tags at tier 1 under the key `mqtt`.
Its `Sink` forwards to the publisher task, which owns the rumqttc client; a second task drives rumqttc's event
loop and sets the will (an NDEATH with the next `bdSeq`) before each reconnect. The publisher queues with
`try_publish` and never waits on rumqttc's send queue, so it always sees a lost connection before the event loop
cleans that queue (a dropped message is a `seq` gap the host answers with a rebirth). `sparkplug.rs` holds the
hand-written prost messages of `sparkplug_b.proto` (protoc is not needed) and `Edge`, the edge node's state with
no I/O (births, deaths, aliases, `seq`), which its unit tests drive directly. DCMD writes go through
`TagService::write` like WebSocket writes. `serve_built` waits for the publisher's NDEATH before stopping the
service.

## Adding a protocol

1. Accept clients and authenticate them with `Shared::authenticate` (tokens are protocol-neutral).
2. Take an id from `AppState::next_id`, implement `Sink` for the client, send `Msg::Open`.
3. Map the protocol's requests to `Msg::Call` closures (or `ask`) on the `TagService` calls above.
4. Send `Msg::Close` when the client goes.

## The OPC UA sink

`opcua.rs` (async-opcua's server, only with an `[opcua]` table) is the second protocol. It opens one reader
client (`Msg::Open` with a token that writes nothing) that holds the subscriptions, in chunks of
`max_tags_per_sub` under keys `"0"`, `"1"`, ...: the union of the tags of the monitored items that are not
`Disabled` and the tags read in the last `READ_HOLD`, so the workers poll only what OPC UA clients use. The node manager (`TagNodes`, an
`InMemoryNodeManagerImpl`) builds one folder per PLC from `worker.structure()`'s catalog and rebuilds it when the
structure `Arc` changes (on `status` and `meta`); the sink's values are pushed into the variables with
`set_values`, which also notifies the monitored items. Writes open one service client per token (lazily; anonymous
sessions share one apart from every config token, and a logged in session's user token is `token:<name>` so no
token name passes as async-opcua's `ANONYMOUS`) and wait for `write_done` by a numeric `reply_to`, so the
service's checks and the audit log apply. `UserAccessLevel` uses the same check as the service
(`Shared::writable_by`). Logix bit strings (BYTE, WORD, DWORD, LWORD; `TagVar::bits`) are lists of BOOLs in the
service and unsigned integers over OPC UA, converted both ways; S7comm-plus already gives integers.

## Tests

- `tagservice_tests.rs`: the service through the WebSocket requests and outbox, and through a recording sink.
- `planner.rs` (the plan itself is `ciplink::planner`, shared with `LogixDriver::read_planned`): `plans_match_the_golden_file` (`tests/fixtures/planner_golden.txt`) pins the planner's output;
  `UPDATE_GOLDEN=1` rewrites the file for an intended change.
- `opcua_tests.rs`: the OPC UA server through async-opcua's client (browse, read, write, monitored items,
  quality on a lost connection, demand-driven polling).
- `testing.rs` holds the only fake PLC (conftest.py's), used by the planner, worker, service and server tests.
