"""
Builds docs/hardware.md (the wiki's Hardware compatibility page) from docs/hardware/results.jsonl, one JSON object
per dated run on a real device.

    python tools/hw/gen_matrix.py           # rewrite docs/hardware.md
    python tools/hw/gen_matrix.py --check   # exit 1 if docs/hardware.md is not what the results give
"""

import json
import os
import sys

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
RESULTS = os.path.join(ROOT, "docs", "hardware", "results.jsonl")
PAGE = os.path.join(ROOT, "docs", "hardware.md")
FIELDS = ("date", "family", "model", "firmware", "protocol", "ciplink_version", "scope", "result", "notes")

# what the drivers support: (family, model, protocol, status without a hardware result); a row leaves "No hardware
# results yet" once a result has its family and protocol and a model containing its model name (or the row is the
# only one of that family and protocol)
SUPPORTED = [
    ("Logix", "ControlLogix", "EtherNet/IP (CIP)", "simulator only"),
    ("Logix", "CompactLogix", "EtherNet/IP (CIP)", "simulator only"),
    ("Logix", "GuardLogix", "EtherNet/IP (CIP)", "simulator only"),
    ("Logix", "Micro800", "EtherNet/IP (CIP)", "simulator only"),
    ("Logix", "Studio 5000 Logix Echo (emulated controller)", "EtherNet/IP (CIP)", "untested"),
    ("SLC 500 / MicroLogix", "SLC 500", "EtherNet/IP (PCCC)", "simulator only"),
    ("SLC 500 / MicroLogix", "MicroLogix", "EtherNet/IP (PCCC)", "simulator only"),
    ("Modbus", "Modbus TCP devices", "Modbus TCP", "simulator only"),
    ("Modbus", "Modbus RTU over TCP (serial device servers)", "Modbus RTU", "simulator only"),
    ("Modbus", "Modbus RTU on a serial port", "Modbus RTU", "untested"),
    ("Siemens S7-1500 / S7-1200", "S7-1500", "S7comm-plus (TLS 1.3)", "simulator only"),
    ("Siemens S7-1500 / S7-1200", "S7-1200", "S7comm-plus (TLS 1.3)", "simulator only"),
    ("Siemens S7 (classic)", "S7-300 / S7-400", "S7comm (ISO-on-TCP)", "simulator only"),
    ("Siemens S7 (classic)", "S7-1200 / S7-1500 with PUT/GET", "S7comm (ISO-on-TCP)", "simulator only"),
    ("CIP", "Other EtherNet/IP devices (generic messages, identity, browsing)", "EtherNet/IP (CIP)",
     "simulator only"),
    ("OPC UA", "OPC UA servers (PLCs, gateways)", "OPC UA (opc.tcp)", "simulator only"),
]

HOW_TO = """\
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
    python tools/hw/append_result.py target/hw/2026-12-01_s7-1500-cpu/summary.json --model "S7-1500 CPU 1516" \\
        --scope "info, browse, reads, 10 min soak" --notes "anything worth knowing"
    ```

3. Check that the new line names no serial number, controller, project or tag name and no address, then commit
   `docs/hardware/results.jsonl` and `docs/hardware.md`. CI fails if the page and the results differ
   (`python tools/hw/gen_matrix.py --check`).
"""


def load(path=RESULTS):
    with open(path, encoding="utf-8") as f:
        return [json.loads(line) for line in f if line.strip()]


def cell(text):
    return str(text if text is not None else "").replace("|", "\\|").replace("\n", " ")


def covered(family, model, protocol, results):
    only = sum(1 for f, _, p, _ in SUPPORTED if (f, p) == (family, protocol)) == 1
    return any(r["family"] == family and r["protocol"] == protocol and (only or model.lower() in r["model"].lower())
               for r in results)


def render(results):
    out = ["# Hardware compatibility", "",
           "Every row below is a dated run of ciplink on a real device; the [simulator](simulator.md) runs the "
           "test suites on every change. The page is generated from `docs/hardware/results.jsonl` by "
           "`tools/hw/gen_matrix.py`; see [Adding a run](#adding-a-run).", "",
           "## Tested on hardware", ""]
    rows = sorted(results, key=lambda r: (r["family"], r["model"], r["date"]))
    if rows:
        out += ["| Family | Model | Firmware | Protocol | Scope | Result | Date | ciplink |",
                "|---|---|---|---|---|---|---|---|"]
        out += [f"| {cell(r['family'])} | {cell(r['model'])} | {cell(r['firmware'])} | {cell(r['protocol'])} | "
                f"{cell(r['scope'])} | {cell(r['result'])} | {cell(r['date'])} | {cell(r['ciplink_version'])} |"
                for r in rows]
        out += ["", "Notes:", ""]
        out += [f"- {r['date']}, {r['model']}: {r['notes']}" for r in rows if r.get("notes")]
    else:
        out += ["No hardware results yet."]
    out += ["", "## No hardware results yet", "",
            "Supported by the drivers, but not yet run on a real device. *Simulator only*: every release passes the "
            "test suites against `ciplink-sim`, which plays the device; *untested*: not even that.", "",
            "| Family | Model | Protocol | Status |", "|---|---|---|---|"]
    for family, model, protocol, status in SUPPORTED:
        if not covered(family, model, protocol, results):
            out.append(f"| {family} | {model} | {protocol} | {status} |")
    return "\n".join(out) + "\n\n" + HOW_TO


def main(argv=None):
    argv = sys.argv[1:] if argv is None else argv
    page = render(load())
    if "--check" in argv:
        with open(PAGE, encoding="utf-8") as f:
            if f.read() != page:
                print("docs/hardware.md is out of date: run python tools/hw/gen_matrix.py", file=sys.stderr)
                return 1
        return 0
    with open(PAGE, "w", encoding="utf-8", newline="\n") as f:
        f.write(page)
    return 0


if __name__ == "__main__":
    sys.exit(main())
