# Siemens S7-1500 and S7-1200

`S7PlusDriver` reads and writes the symbolic tags of Siemens S7-1500 and S7-1200 CPUs over S7comm-plus, the
protocol TIA Portal and Siemens HMIs use. It needs **secure PG/HMI communication** (TLS 1.3; S7-1500
firmware 2.9 or later, S7-1200 firmware 4.5 or later; port 102). It runs on the same session as `LogixDriver`, so async calls, subscriptions, connection events,
reconnect and keep-alive work as described in [Async, subscriptions and reconnect](sessions.md).

All names below are invented.

=== "Python"

    ```python
    from ciplink import S7PlusDriver

    with S7PlusDriver("192.0.2.30") as plc:
        print(plc.name, plc.certificate_fingerprint)     # "PLC_Line1" "AB:CD:..." (pin it, see below)
        print(plc.read("Line1.Conveyor.Speed"))          # Tag(tag='Line1.Conveyor.Speed', value=1.5, type='REAL', ...)
        tags = plc.read("Line1.Items[3]", "Line1.Stamp", "StartButton")
        plc.write(("Line1.Conveyor.Speed", 2.5), ("Line1.Label", "Mix2"))
        print(plc.get_plc_info())                        # name, order number, firmware, TIA version, limits
    ```

=== "Rust"

    ```rust
    use ciplink::prelude::*; // the Driver and Cip traits
    use ciplink::s7plus::{S7PlusDriver, S7PlusOptions};
    use ciplink::Value;

    let plc = S7PlusDriver::new("192.0.2.30", S7PlusOptions::default())?;
    plc.open()?;
    println!("{:?}", plc.certificate_fingerprint());
    for tag in plc.read(&["Line1.Conveyor.Speed", "Line1.Items[3]", "StartButton"])? {
        println!("{} = {:?} ({:?})", tag.tag, tag.value, tag.data_type);
    }
    plc.write(&[("Line1.Conveyor.Speed", Value::Real(2.5))])?;
    ```

=== "C#"

    ```csharp
    using Ciplink;

    using var plc = new S7PlusDriver("192.0.2.30", new S7PlusOptions());
    plc.Open();
    Console.WriteLine(plc.CertificateFingerprint);
    foreach (Tag tag in plc.Read("Line1.Conveyor.Speed", "Line1.Items[3]", "StartButton"))
        Console.WriteLine($"{tag.Name} = {tag.Value}");
    plc.Write(("Line1.Conveyor.Speed", 2.5), ("Line1.Label", "Mix2"));
    ```

=== "C++"

    ```cpp
    #include <iostream>
    #include "ciplink.hpp"

    ciplink::S7Plus plc("192.0.2.30");
    plc.open();
    for (const ciplink::Tag& tag : plc.read({"Line1.Conveyor.Speed", "Line1.Items[3]", "StartButton"}))
        std::cout << tag.tag << " = " << ciplink::to_json(tag.value) << "\n";
    plc.write_tag("Line1.Conveyor.Speed", 2.5);
    ```

=== "C"

    ```c
    #include <stdio.h>
    #include "ciplink.h"

    CiplinkDriver *plc = NULL;
    ciplink_s7plus_new("192.0.2.30", NULL, &plc);
    if (ciplink_open(plc) == CIPLINK_STATUS_OK) {
        const char *tags[] = {"Line1.Conveyor.Speed", "Line1.Items[3]", "StartButton"};
        char *json = NULL;
        if (ciplink_read(plc, tags, 3, &json) == CIPLINK_STATUS_OK) {
            printf("%s\n", json);
            ciplink_string_free(json);
        }
    }
    ciplink_driver_free(plc);
    ```

## Tag names

Names are the ones TIA Portal shows:

| Name | Means |
|---|---|
| `Line1.Count` | member `Count` of data block `Line1` |
| `Line1.Conveyor.Speed` | a member of a structure, UDT or FB instance, any depth |
| `"Line1".Conveyor` | double quotes around a segment are accepted and stripped |
| `Line1.Items[3]` | an array element, by its declared index (`ARRAY[1..50]` starts at 1) |
| `Line1.Recipes[2].Speed` | a member of an element of an array of structures |
| `Line1.Conveyor`, `Line1.Recipes` | a whole structure or array of structures: a dict / list of dicts |
| `Line1.Pump1` | a whole FB instance: a dict of its members, read one by one |
| `StartButton` | a PLC tag of the I, Q or M area, by its bare name |

An exact match is tried first, then one that ignores case. A whole data block is not a tag: read its members.

## Tag list and CPU information

`open` browses the symbol table (a few seconds for a large program; `init_tags=False` defers it to the first
request that needs it). Then, without further I/O:

- `tags` holds the data blocks and the I, Q and M PLC tags, `data_types` the structure types they use. A data
  block's comment is its tag's `description` (None without one; member comments are not read). A PLC data type
  (UDT) has its TIA name, taken from the PLC's block list; if any of the list's UDTs cannot be matched to a type
  for sure, all UDTs keep their type IDs (`0x91000005`), as do FB interfaces. A data block's own type has the block's
  name, and a STRUCT declared inline (not as a UDT) is named after where it is: `MyUdt_Inner_Struct`,
  `MyUdt_Inner_Deep_Struct` for one inside it, `MyDB_Loose_Struct` for one in a data block;
- `tag_list()` is the flat list an HMI tag browser shows: every member of every structure, elementary arrays as
  one entry, with type, dimensions, access path, CRC and the HMI flags (visible, accessible, read-only). The flags
  are reported, not enforced: a write to a member TIA marks read-only for HMIs is sent like any other;
- `get_tag_info(name)` resolves one name the same way.

`refresh_tags()` browses again and says whether anything changed, and `tags_version()` (`tags_version` in Python,
`TagsVersion` in C#, `ciplink_s7plus_tags_version` in C) counts the browses whose result differed, without I/O. A
program download is noticed on its own. Every address carries the symbol CRC of its path (an array element its
array's), which the PLC checks, and the value of a whole structure is checked against its type and the type's
interface version. A stale address is refused, the driver browses once and sends the read or write again (at most
one such browse a minute; in between, the item fails with `table_changed`). Two changes are not caught: a download
that only changes an upper bound of a multi-dimensional array, which no CRC covers, and a data block renumbered so
that a name lands on a member of the same name and type in another block. Call `refresh_tags()` after such a
download. If a CPU refuses the check of an address right after a browse, that address is read without it from then
on and a warning is logged.

`get_plc_info()` returns the CPU name, order number, serial number, hardware and firmware version, the TIA Portal
version and project name, the protection level and the read / write item limits.

## Values

| S7 type | Value |
|---|---|
| BOOL | bool |
| BYTE, WORD, DWORD, LWORD | unsigned integer (USInt, UInt, UDInt, ULInt) |
| SINT, INT, DINT, LINT, USINT, UINT, UDINT, ULINT | integer of that size |
| REAL, LREAL | float |
| CHAR, WCHAR, STRING, WSTRING | string |
| TIME, S5TIME | milliseconds (DInt) |
| LTIME | nanoseconds (LInt) |
| DATE, TIME_OF_DAY, LTOD, DATE_AND_TIME, LDT, DTL | ISO 8601 string in the PLC's clock: `"2026-11-18T16:34:46.100000000"` |
| ANY | bytes |
| HW_ANY, HW_IO, ..., DB_ANY | unsigned integer |
| structure, UDT, FB instance, IEC_TIMER, system types | dict of the members (a member the driver cannot decode is its raw bytes; the others still decode) |
| arrays | list (a BOOL array as one bool per element, a STRING or date array as one string per element) |

A result's type is the S7 type name: `"WORD"`, `"DTL"`, `"REAL[50]"`, `"STRING[2]"`, `"DINT[4,16]"`.

A value the PLC holds that its type cannot (a DTL of month 13 or an all-zero DATE_AND_TIME, written byte by byte
or member by member; a TIME_OF_DAY past midnight) is that tag's `BadValue` error, such as `invalid DTL from the
PLC: month 13`, rather than a date that looks right.

Writes take the same forms. A whole structure or UDT, or one element of an array of them, takes a dict with every
member; the driver reads it first, to send the PLC's own type and version back, so it costs one more request. Not
writable: timers and FB instances (write their members), whole arrays of structures, of STRING, WSTRING,
DATE_AND_TIME or DTL, and whole BOOL arrays (write their elements). A value that does
not fit the type is that tag's `BadValue` error; the other tags of the call are still written. DATE holds
1990-01-01 to 2169-06-06, DATE_AND_TIME 1990 to 2089, DTL and LDT 1970-01-01 to 2262-04-11T23:47:16.854775807. A
REAL takes NaN and infinity, but a finite number beyond its range is `BadValue`, not infinity.

## Batching and limits

- Reads and writes are split by the PLC's item limit (100 items per request on the CPUs seen), and reads queued
  while one is in flight go out together.
- A tag that fails has its own error (unknown name, index out of range, refused by the PLC); the other tags are
  unaffected.
- A whole multi-dimensional array reads as one flat list, last index fastest: `ARRAY[0..1, 0..2] OF INT` comes back
  as `[Grid[0,0], Grid[0,1], Grid[0,2], Grid[1,0], ...]` (the type says the shape, `INT[2,3]`). Its elements read
  and write by name (`Line1.Grid[1,2]`), BOOL arrays and arrays inside structures included.
- A CPU refuses a large whole array of structures (in an optimized block) with item error -47. The driver then
  reads its elements, in requests of the PLC's item limit, and returns the array as usual; an element that fails
  fails the array, and its error names the element.
- A whole FB instance (`Line1.Pump1`, a multi-instance) is read member by member, nested FB instances too, and
  returned as a dict by member name; a member that fails fails the instance, and its error names the member.

## TLS and certificate pinning

The PLC's certificate is not verified by default (CPUs use self-signed certificates). The driver exposes the
SHA-256 fingerprint of the certificate it was shown, so you can pin it: connect once, check the fingerprint
against the one in TIA Portal or the CPU's web server, and pass it from then on.

```python
plc = S7PlusDriver("192.0.2.30", tls_fingerprint="AB:CD:EF:...")   # hex, with or without ':'
```

With a pin, a different certificate fails `open` with a `CommError` before anything is sent.

## Not supported

- The legacy non-TLS login (S7-1500 firmware before 2.9, S7-1200 before 4.5) and password-protected access
  (legitimation).
- Member comments: only data block comments are read (`description` of a data block in `tags`).
- Siemens trends and traces, alarms, and CPU start / stop or downloads.

## Testing without a PLC

The [simulator](simulator.md) plays an S7-1500 when its configuration's top-level key is `s7plus`:

```bash
ciplink-sim --config tools/sim/example_s7plus.json --port 1102
```

and `S7PlusDriver("127.0.0.1:1102")` talks to it like to a CPU.
