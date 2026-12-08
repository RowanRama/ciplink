# Hardware compatibility

Every row below is a dated run of ciplink on a real device; the [simulator](simulator.md) runs the test suites on every change. The page is generated from `docs/hardware/results.jsonl` by `tools/hw/gen_matrix.py`; see [Adding a run](#adding-a-run).

## Tested on hardware

| Family | Model | Firmware | Protocol | Scope | Result | Date | ciplink |
|---|---|---|---|---|---|---|---|
| Logix | ControlLogix 5560 (1756-L63) | 20.19 | EtherNet/IP (CIP) | read-only parity with the reference driver (tag list upload, info, reads of every tag, struct members, missing tags, clock, descriptions, lazy tags, tag cache file), 2 min soak; tests/online reads and writes of every tag type in tests/pycomm3.L5X | pass | 2026-12-08 | 0.3.7 |
| Logix | GuardLogix 5580 controller | 37.13 | EtherNet/IP (CIP) | read-only parity with the reference driver: tag list upload, controller info, reads of every scalar and array tag and of struct members, missing tags, clock, tag table check, descriptions, lazy tags, tag cache file | pass | 2026-10-20 | 0.3.0 |
| Siemens S7 (classic) | CPU 1212C (S7-1200 / S7-1500 with PUT/GET) | V2.2.0 | S7comm (ISO-on-TCP) | tools/hw/s7_readonly.py with a 2 min soak; reads and writes of every type of a standard-access DB, M area, inputs and outputs read only | pass | 2026-12-08 | 0.3.7 |
| Siemens S7-1500 / S7-1200 | S7-1500 F-CPU | V3.1 | S7comm-plus (TLS 1.3) | bench checks: TLS connect and certificate pinning, browse, reads over every type of the program, 60 s idle with keep-alive | pass | 2026-11-19 | 0.3.7 (pre-release) |

Notes:

- 2026-12-08, ControlLogix 5560 (1756-L63): tools/hw/readonly_parity.py: all 23 steps (384 request frames) byte-identical to the reference driver, no result or value differences; soak: 275 cycles of all 224 tags, no errors or reconnects, 279-541 ms a cycle. tests/online in Run mode: 592 of 593 pass, every write included; the failure is the test project's own race (one rung clears read_bool_ary1[0..63] and a later rung sets bit 45, so reads between them see it false about 12% of the time, the same for every read form).
- 2026-10-20, GuardLogix 5580 controller: tools/hw/readonly_parity.py: all 23 steps (383 request frames) byte-identical to the reference driver (v0.2.0), no result mismatches; the 77 value-only differences are live data changing between the two runs.
- 2026-12-08, CPU 1212C (S7-1200 / S7-1500 with PUT/GET): tools/hw/s7_readonly.py: all steps pass; soak 12,718 cycles, no errors or reconnects, 7.6-14.9 ms a cycle. A test script on a DB with every type firmware V2.2 has (BOOL to LREAL, CHAR, STRING, TIME, DATE, TOD, DTL, BOOL/INT/REAL arrays): 52 of 52 checks pass, reads singly and in one call equal the start values and an independent decoding of the raw bytes; every type written, read back and restored; 1,000 bytes of M area and 100 tags in one call split across the 240-byte PDU; a missing DB (0x0A) and an address past the end (0x05) fail only their own tag. Firmware V2.2 has no S7comm-plus with TLS, so only the classic driver applies to this CPU.
- 2026-11-19, S7-1500 F-CPU: Browse: 92 data blocks and 1,011 types in 2.6 s, all 18,633 symbols resolve as captured. 251 names read in one call (three requests, 92 ms). Two read bugs found on the bench were fixed before the release (whole structures need CRC 0; arrays of structures arrive packed). One BOOL was toggled and restored with permission. Not verified: multi-dimensional element order, arrays of DTL, string-array offsets.

## No hardware results yet

Supported by the drivers, but not yet run on a real device. *Simulator only*: every release passes the test suites against `ciplink-sim`, which plays the device; *untested*: not even that.

| Family | Model | Protocol | Status |
|---|---|---|---|
| Logix | CompactLogix | EtherNet/IP (CIP) | simulator only |
| Logix | Micro800 | EtherNet/IP (CIP) | simulator only |
| Logix | Studio 5000 Logix Echo (emulated controller) | EtherNet/IP (CIP) | untested |
| SLC 500 / MicroLogix | SLC 500 | EtherNet/IP (PCCC) | simulator only |
| SLC 500 / MicroLogix | MicroLogix | EtherNet/IP (PCCC) | simulator only |
| Modbus | Modbus TCP devices | Modbus TCP | simulator only |
| Modbus | Modbus RTU over TCP (serial device servers) | Modbus RTU | simulator only |
| Modbus | Modbus RTU on a serial port | Modbus RTU | untested |
| Siemens S7-1500 / S7-1200 | S7-1200 | S7comm-plus (TLS 1.3) | simulator only |
| Siemens S7 (classic) | S7-300 / S7-400 | S7comm (ISO-on-TCP) | simulator only |
| CIP | Other EtherNet/IP devices (generic messages, identity, browsing) | EtherNet/IP (CIP) | simulator only |
| OPC UA | OPC UA servers (PLCs, gateways) | OPC UA (opc.tcp) | simulator only |

## Adding a run

Every runner only reads, takes the device address as a required argument (there is no default device), and writes
`target/hw/<YYYY-MM-DD>_<product>/summary.json`: the device's vendor, product name, product code and firmware
(never its serial number, controller or project name), the ciplink version and git commit, pass or fail and the
time of every step. It exits non-zero if any step failed.

1. Run the runner for the device, with ciplink installed (`maturin develop --release`, or the wheel):

    ```sh
    python tools/hw/readonly_parity.py --address 192.0.2.10    # Logix: frames compared with the reference driver
    python tools/hw/s7plus_readonly.py --address 192.0.2.20    # S7comm-plus: CPU info, browse, a sample of reads
    python tools/hw/s7_readonly.py --address 192.0.2.50 --slot 2 --read DB1.DBW0:INT MW10   # classic S7
    python tools/hw/modbus_readonly.py --address tcp://192.0.2.30 --read "hr0{10}" "ir0{4}"
    python tools/hw/slc_readonly.py --address 192.0.2.40 --read "N7:0{10}" F8:0 B3:0
    python tools/hw/opcua_readonly.py --address opc.tcp://192.0.2.60:4840 --read "ns=2;s=Line1.Speed"
    ```

    Every runner also takes `--soak SECONDS` (repeat the reads that long and record errors, reconnects and
    latency) and `--watch [SECONDS]` (poll and log every connection event with a timestamp while you pull the
    cable or download the PLC; Ctrl+C ends it). The Logix runner does them after its comparison, with the tag
    table version in the watch log.

2. Append the run to `docs/hardware/results.jsonl`; this also regenerates this page. `--model` is required and
   must contain the model name listed under *No hardware results yet* (e.g. "ControlLogix 5580", "SLC 500 5/05"),
   so that row leaves the list; devices report catalog numbers, which match no row:

    ```sh
    python tools/hw/append_result.py target/hw/2026-12-01_s7-1500-cpu/summary.json --model "S7-1500 CPU 1516" \
        --scope "info, browse, reads, 10 min soak" --notes "anything worth knowing"
    ```

3. Check that the new line names no serial number, controller, project or tag name and no address, then commit
   `docs/hardware/results.jsonl` and `docs/hardware.md`. CI fails if the page and the results differ
   (`python tools/hw/gen_matrix.py --check`).
