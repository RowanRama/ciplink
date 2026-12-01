# Classic S7comm driver: protocol notes and design

Status: implemented on `wave3/s7-classic`: the Rust core (`crates/ciplink/src/s7`), the simulator
(`crates/ciplink-sim/src/s7.rs`), every binding, the tag server (`protocol = "s7"`) and the user guide
(`docs/s7.md`). Simulator only: no hardware run yet.

This page is for the engineers who build it; it is not part of the published wiki. Read
[session-core.md](session-core.md) first: queue, session thread, reconnect, keep-alive, subscriptions and stats are
reused as they are.

## Clean-room rule

Written from public protocol descriptions only, in our own words below. No code or tables were taken from Snap7,
python-snap7, libnodave, plc4x, the Wireshark sources or any other S7 implementation, and the S7comm-plus code in
this repository was not used for the protocol (only its date and BCD helpers, which are ours). The simulator has
its own codec so the tests are differential: a misunderstanding has to be made twice, independently, to pass.

Sources:

- RFC 1006, *ISO Transport Service on top of the TCP* (TPKT, port 102).
- ISO/IEC 8073 / ITU-T X.224, *Connection-mode transport protocol*, class 0 (CR, CC, DR, DT TPDUs and their
  parameters: TPDU size C0, calling TSAP C1, called TSAP C2).
- The field descriptions of the Wireshark S7comm dissector as published in the Wireshark display filter reference
  (`s7comm.*` field names: header, ROSCTR, parameter and data lengths, error class / code, function codes, item
  syntax ID, transport sizes, area codes, return codes, userdata method / type / function group / subfunction). Only
  the published field list, not the dissector source.
- Siemens, *System Software for S7-300/400 System and Standard Functions*, reference manual, chapter *System Status
  Lists (SSL)*: SSL-ID W#16#xy11 (module identification) and W#16#xy1C (component identification), their record
  layouts and indexes.
- Siemens TIA Portal help / FAQ texts on *PUT/GET communication* and *optimized block access* (what has to be set on
  an S7-1200 / S7-1500), and the documented rack / slot positions of S7-300 / S7-400 / S7-1200 / S7-1500 CPUs.

## Wire format

Big endian throughout.

### TPKT and COTP

```text
TPKT  03 00 LL LL                      version 3, reserved, length of the whole frame (header included)
CR    LI E0 00 00 00 01 00 params      LI = length of the rest of the header; dst ref 0, src ref 1, class 0
      C0 01 0A                         TPDU size 2^10 = 1024 (what we ask for)
      C1 02 hh ll                      calling (local) TSAP, 0x0100 by default
      C2 02 hh ll                      called (remote) TSAP: connection type << 8 | rack * 32 + slot
CC    LI D0 dst src class params       accepted; may carry C0 with a smaller size
DR    LI 80 ...                        refused (wrong TSAP, no free connection)
DT    02 F0 xx payload                 data; bit 0x80 of xx = EOT (last frame of an S7 PDU)
```

Connection types (high byte of the remote TSAP): 1 PG, 2 OP, 3 S7 basic. The driver splits a PDU into DT frames that
fit the confirmed TPDU and joins incoming frames until EOT.

### S7 header

```text
32 RR 00 00 RF RF PL PL DL DL [EC EE]
32      protocol ID
RR      ROSCTR: 01 job, 02 ack, 03 ack-data, 07 userdata
00 00   redundancy identification
RF RF   PDU reference (the reply echoes it; we count from 1 and check it)
PL PL   parameter length
DL DL   data length
EC EE   error class and code: ack and ack-data only (12-byte header), 0000 = none
```

Error classes: 81 application relationship, 82 object definition, 83 no resources, 84 service processing,
85 supplies, 87 access. Codes seen in documentation: **8104** (function / context not supported: what an S7-1200 /
S7-1500 answers when PUT/GET is off), **8500** (the PDU is too long for the negotiated size; also the simulator's
answer to an over-long request or reply, our choice).

### Setup communication (function F0)

```text
job param   F0 00 AA AA BB BB PP PP    max AmQ calling, max AmQ called, PDU size asked for
ack-data    F0 00 AA AA BB BB PP PP    what was negotiated (the smaller of both sides)
```

We ask for AmQ 1 / 1 (the session thread sends one request at a time) and `pdu_size` (default 960). S7-300 CPUs
answer 240, newer ones 480 or 960.

### Read Var (04) and Write Var (05)

```text
param   FF NN item*NN                  FF = 04 read / 05 write, NN items
item    12 0A 10 TS CC CC DB DB AR AD AD AD
        12 variable specification, 0A length of the rest, 10 syntax ID S7ANY
        TS transport size: 01 BIT, 02 BYTE (also 03 CHAR, 04 WORD, 05 INT, 06 DWORD, 07 DINT, 08 REAL),
           1C COUNTER, 1D TIMER
        CC count of TS elements; DB DB number (0 outside DBs)
        AR area: 81 I, 82 Q, 83 M, 84 DB, 85 DI, 86 L, 87 V, 1C counters, 1D timers
        AD 24-bit address: byte * 8 + bit; for timers and counters the number itself
```

The driver uses only BIT (one BOOL), BYTE (everything else, `count` = bytes) and TIMER / COUNTER (2 bytes each).
That keeps decoding in one place (ours) and avoids per-type transport sizes.

```text
read reply data    per item: RC TS LL LL data [fill]
write job data     per item: 00 TS LL LL data [fill]
write reply data   per item: RC
```

- `TS` of a data item: 03 BIT, 04 BYTE/WORD/DWORD, 05 INTEGER (lengths in **bits**), 07 REAL, 09 OCTET STRING
  (lengths in **bytes**). We send 03 for a bit (length 1), 04 for bytes, 09 for timers and counters.
- A fill byte follows an odd-length item, except after the last.
- `RC` return codes: FF success, 01 hardware fault, 03 access not allowed, 05 address out of range, 06 data type
  not supported, 07 data type inconsistent, 0A object does not exist. A failed item has no data (`RC 00 00 00`).

### Size limits

With PDU size `P`:

| | bytes |
|---|---|
| Read request | 10 + 2 + 12n <= P (19 items at 240) |
| Read reply | 12 + 2 + sum(4 + len + fill) <= P; one item holds P - 18 bytes (222 at 240) |
| Write request | 10 + 2 + sum(12 + 4 + len + fill) <= P; one item holds P - 28 bytes (212 at 240) |

`max_items` (default 20) caps the items per request on top: not negotiated, some CPUs are said to refuse more. A
16-bit length in bits limits one byte item to 8,190 bytes, irrelevant below PDU 8 KB.

### Read SZL (userdata)

```text
param    00 01 12 04 11 44 01 00       head 000112, length 4, method 11 (request), type 4 / group 4 (CPU
                                       functions), subfunction 01 (read SZL), sequence 0
data     FF 09 00 04 II II XX XX       return code FF, octet string, length 4, SZL ID, index
reply    00 01 12 08 12 84 01 SQ DU LD EE EE
                                       method 12 (response), type 8 / group 4, subfunction 1, sequence, data
                                       unit reference, last data unit (00 = last), error code (0000 = none)
         FF 09 LL LL II II XX XX RL RL RC RC records
                                       SZL ID, index, record length, record count, records
```

We read single records so a reply always fits one PDU: 0x0111 index 1 (module: order number in the MLFB field),
index 7 (firmware: `Ausbg` = 'V' and the major version, `Ausbe` = minor and patch), and 0x011C indexes 1 (station
name), 2 (module name), 5 (serial number), 7 (module type name), text up to the first NUL. A CPU without a list
answers with a non-zero error code and data `0A 00 00 00`: that field is None.

## Design

| Topic | Decision |
|---|---|
| Module | `ciplink::s7` (`S7Driver`, `S7Options`, `CpuInfo`, `Address`), separate from `ciplink::s7plus`. Files: `address.rs` (parser), `pdu.rs` (TPKT, COTP, PDUs, pure), `value.rs` (bytes <-> `Value`, pure), `plan.rs` (items and packing, pure), `driver.rs` (state, `Protocol`, public driver). |
| Session | `S7` implements `Protocol` like Modbus: `open` = TCP + COTP + setup; `merges_reads` true; keep-alive = Read SZL 0x0111/1 (any answer proves the link); every link failure, timeout, malformed reply or wrong PDU reference drops the link and the session reconnects. Ok(false) from `open` when the CPU sends a DR. |
| Values | Shared with S7comm-plus (`s7plus::values` helpers made `pub(crate)`): BYTE/WORD/DWORD/LWORD unsigned, TIME / S5TIME / timers ms, dates ISO strings. |
| Writes | Packed into as few requests as fit, in order. BOOL arrays are written bit by bit (BIT items), never read-modify-write. A link lost mid-call: confirmed tags keep their results, the tag in flight "may have been applied", later ones "not sent" (as Modbus). A link lost on the first request fails the call. |
| Header errors | A non-zero error class in a reply fails that request's tags (link kept); 8104 maps to `Access`, 8500 to `BadRequest`, others `Device`. |
| Item errors | 03 `Access`, 05 and 0A `NotFound`, 06 `BadRequest`, 07 `BadValue` on a write, others `Device`; the code is in the message. |
| Server | `protocol = "s7"`, `[plc.X.s7]` options plus `[plc.X.s7.tags]` (name = address). The catalog lists the named tags; the planner is off (the core packs by PDU). |

## Open questions (need hardware)

- Whether a CPU with PUT/GET off answers 8104 in the header (assumed, from the documentation) or per-item 03.
- Whether S7-1500 accepts more than 20 items per request at PDU 960 (we stay at 20 by default).
- The SZL indexes an S7-1200 / S7-1500 implements (we treat missing ones as None).
- Timer and counter addresses (number, not number * 8) on a real S7-300.
