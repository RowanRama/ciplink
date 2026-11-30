"""
What the read-only hardware runners share: timed steps, the run directory, summary.json, and the soak and watch
loops.  A run lands in ``target/hw/<YYYY-MM-DD>_<product-slug>/summary.json``:

    {"date", "family", "protocol",
     "device": {"vendor", "product_name", "product_code", "firmware"},   never a serial, controller or project name
     "ciplink_version", "git_commit", "result": "pass" | "fail",
     "steps": [{"name", "ok", "ms", "error", ...}], "soak": {...}, "watch": {...},
     "scope": "..."}   optional: append_result.py's default scope instead of the step names

``tools/hw/append_result.py`` turns one into a line of docs/hardware/results.jsonl.
"""

import datetime
import json
import os
import re
import statistics
import subprocess
import threading
import time

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
OUT = os.path.join(ROOT, "target", "hw")
STOP = threading.Event()  # ends a soak or watch early (tests set it; Ctrl+C ends them too)


def stamp():
    """the local time with milliseconds, for event logs"""
    return datetime.datetime.now().astimezone().isoformat(timespec="milliseconds")


def slug(text):
    return re.sub(r"[^a-z0-9]+", "-", (text or "").lower()).strip("-") or "device"


def firmware(revision):
    """``major.minor`` from an identity revision ``{"major", "minor"}``, None without one"""
    return f"{revision['major']}.{revision['minor']}" if revision else None


def git_commit():
    try:
        return subprocess.run(["git", "rev-parse", "--short=12", "HEAD"], cwd=ROOT, capture_output=True,
                              text=True, check=True).stdout.strip()
    except (OSError, subprocess.CalledProcessError):
        return None


def run_dir(out, product_name):
    """``<out>/<YYYY-MM-DD>_<product-slug>``, made if missing"""
    path = os.path.join(out, f"{datetime.date.today().isoformat()}_{slug(product_name)}")
    os.makedirs(path, exist_ok=True)
    return path


def add_common_args(parser):
    """--address (required: a runner never has a default device), --out, --soak and --watch"""
    parser.add_argument("--address", required=True, help="the device to read (no default, on purpose)")
    parser.add_argument("--out", default=OUT, help="where run directories go (default target/hw)")
    parser.add_argument("--soak", type=float, metavar="SECONDS",
                        help="repeat the read set this long, recording errors, reconnects and latency")
    parser.add_argument("--watch", type=float, metavar="SECONDS", nargs="?", const=0.0,
                        help="poll the read set and log connection events with timestamps, for cable-pull and "
                             "download-during-poll checks (no value or 0: until Ctrl+C)")
    parser.add_argument("--interval", type=float, default=0.5, help="seconds between watch polls")


class Run:
    """the steps of one run, each timed and recorded as passed or failed"""

    def __init__(self, family, protocol):
        self.family, self.protocol = family, protocol
        self.steps = []
        self.extra = {}

    def step(self, name, fn, check=None):
        """runs fn(); the step fails if it raises or check(value) returns an error text"""
        start = time.perf_counter()
        value, error = None, None
        try:
            value = fn()
            error = check(value) if check else None
        except Exception as err:
            error = f"{type(err).__name__}: {err}"
        self.steps.append({"name": name, "ok": error is None, "ms": round(1e3 * (time.perf_counter() - start), 1),
                           "error": error})
        print(f"{'ok  ' if error is None else 'FAIL'} {name:<20} {self.steps[-1]['ms']:>9} ms"
              + (f"  {error}" if error else ""))
        return value

    def note(self, **fields):
        """adds fields to the last step (counts, sizes)"""
        self.steps[-1].update(fields)

    @property
    def ok(self):
        return bool(self.steps) and all(s["ok"] for s in self.steps)

    def write(self, out, device, version=None):
        """writes summary.json into the run directory of today and the product; returns its path"""
        if version is None:
            import ciplink

            version = ciplink.__version__
        device = {k: device.get(k) for k in ("vendor", "product_name", "product_code", "firmware")}
        summary = {"date": datetime.date.today().isoformat(), "family": self.family, "protocol": self.protocol,
                   "device": device, "ciplink_version": version, "git_commit": git_commit(),
                   "result": "pass" if self.ok else "fail", "steps": self.steps, **self.extra}
        path = os.path.join(run_dir(out, device["product_name"]), "summary.json")
        with open(path, "w") as f:
            json.dump(summary, f, indent=1)
        print(f"{summary['result']}: {path}")
        return path


def failed(tags):
    """the number of failed tags in a read result (one Tag or a list)"""
    tags = tags if isinstance(tags, list) else [tags]
    return sum(1 for t in tags if t.error is not None)


def check_tags(tags):
    if tags == []:
        return "nothing to read"
    n = failed(tags)
    return f"{n} tag(s) failed" if n else None


def soak(run, driver, read, seconds):
    """repeats read() for ``seconds`` (at least once), recording errors, connection events and latency"""
    events = []
    driver.on_connection(lambda e: events.append(e.event))
    latencies, errors, cycles = [], 0, 0

    def loop():
        nonlocal errors, cycles
        deadline = time.monotonic() + seconds
        stop = False
        while True:
            start = time.perf_counter()
            try:
                errors += failed(read())
            except KeyboardInterrupt:  # Ctrl+C ends the soak early; what ran so far is still recorded
                stop = True
            except Exception:
                errors += 1
            latencies.append(1e3 * (time.perf_counter() - start))
            cycles += 1
            if stop or time.monotonic() >= deadline or STOP.is_set():
                return

    try:
        run.step("soak", loop, check=lambda _: f"{errors} error(s), {events.count('disconnected')} disconnect(s)"
                 if errors or "disconnected" in events else None)
    finally:
        driver.on_connection(None)
    ordered = sorted(latencies)
    run.extra["soak"] = {
        "seconds": seconds, "cycles": cycles, "errors": errors,
        "disconnects": events.count("disconnected"), "reconnects": events.count("connected"),
        "latency_ms": {"min": round(ordered[0], 1), "avg": round(statistics.fmean(ordered), 1),
                       "p95": round(ordered[int(0.95 * (len(ordered) - 1))], 1), "max": round(ordered[-1], 1)},
    }
    print("soak:", json.dumps(run.extra["soak"]))


def watch(run, driver, read, seconds, interval, describe=None):
    """
    Polls read() every ``interval`` seconds for ``seconds`` (0 or None: until Ctrl+C or STOP) and logs, with
    timestamps, every connection event and every change of the poll's outcome (``describe()`` adds a text that is
    logged when it changes, e.g. the tag table version).  The operator pulls the cable or downloads the PLC; this
    only records.  The step passes if the last poll read every tag.
    """
    events = []

    def log(text):
        events.append({"time": stamp(), "event": text})
        print(f"{events[-1]['time']}  {text}", flush=True)

    driver.on_connection(lambda e: log(e.event + (f" ({e.error})" if e.error else "")
                                       + (f" attempt {e.attempt}" if e.event == "reconnecting" else "")))
    last = None

    def loop():
        nonlocal last
        deadline = time.monotonic() + seconds if seconds else None
        log("watch started")
        try:
            while not STOP.is_set() and (deadline is None or time.monotonic() < deadline):
                try:
                    n = failed(read())
                    state = "read ok" if not n else f"read: {n} tag(s) failed"
                except Exception as err:
                    state = f"read failed: {type(err).__name__}: {err}"
                if describe:
                    state += f"; {describe()}"
                if state != last:
                    log(state)
                    last = state
                STOP.wait(interval)
        except KeyboardInterrupt:
            pass
        log("watch ended")
        return last

    try:
        run.step("watch", loop, check=lambda state: None if state and state.startswith("read ok")
                 else f"last poll: {state}")
    finally:
        driver.on_connection(None)
    run.extra["watch"] = {"interval": interval, "events": events}
