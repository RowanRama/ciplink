"""
Appends one run (a runner's summary.json) to docs/hardware/results.jsonl and regenerates docs/hardware.md.

    python tools/hw/append_result.py target/hw/<date>_<product>/summary.json --model M [--scope S] [--notes N]

The model must contain the model name the page lists under "No hardware results yet" (gen_matrix.SUPPORTED), e.g.
"ControlLogix 5580", "SLC 500 5/05" or "S7-1500 CPU 1516-3 PN/DP", so that row leaves the list; devices report
catalog numbers, which match no row.

The line holds the date, family, model, firmware, protocol, ciplink version, scope, result and notes; nothing else
of the summary (no product code, address or names).  Read it before committing.
"""

import argparse
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import gen_matrix  # noqa: E402


def entry(summary, model, scope=None, notes=None):
    steps = summary["steps"]
    if scope is None:
        scope = summary.get("scope") or "read-only: " + ", ".join(s["name"] for s in steps)
    if notes is None:
        parts = []
        failed = [s["name"] for s in steps if not s["ok"]]
        if failed:
            parts.append("failed steps: " + ", ".join(failed))
        soak = summary.get("soak")
        if soak:
            lat = soak["latency_ms"]
            parts.append(f"soak {soak['seconds']:g} s: {soak['cycles']} cycles, {soak['errors']} errors, "
                         f"{soak['disconnects']} disconnects, {soak['reconnects']} reconnects, latency "
                         f"{lat['avg']} ms average, {lat['p95']} ms p95, {lat['max']} ms max")
        watch = summary.get("watch")
        if watch:
            events = [e["event"].split(" (")[0] for e in watch["events"]]
            parts.append(f"watch: {events.count('disconnected')} disconnects, {events.count('connected')} reconnects")
        notes = "; ".join(parts) + "." if parts else ""
    return {"date": summary["date"], "family": summary["family"],
            "model": model, "firmware": summary["device"]["firmware"],
            "protocol": summary["protocol"], "ciplink_version": summary["ciplink_version"], "scope": scope,
            "result": summary["result"], "notes": notes}


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("summary", help="a runner's summary.json")
    parser.add_argument("--model", required=True,
                        help='the model to list, containing a supported model name (e.g. "ControlLogix 5580")')
    parser.add_argument("--scope", help="what was tested, in a few words (default: the runner's scope or the step "
                                        "names)")
    parser.add_argument("--notes", help="notes (default: failed steps, soak and watch figures)")
    parser.add_argument("--results", default=gen_matrix.RESULTS)
    args = parser.parse_args(argv)
    with open(args.summary, encoding="utf-8") as f:
        line = entry(json.load(f), args.model, args.scope, args.notes)
    with open(args.results, "a", encoding="utf-8", newline="\n") as f:
        f.write(json.dumps(line, ensure_ascii=False) + "\n")
    print(json.dumps(line, indent=1, ensure_ascii=False))
    if args.results == gen_matrix.RESULTS:
        gen_matrix.main([])
    return 0


if __name__ == "__main__":
    sys.exit(main())
