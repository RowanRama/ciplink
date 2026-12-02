"""
The read-only hardware runners of tools/hw against ciplink-sim (never a real device): each writes summary.json and
exits 0 on a clean run, 1 when a step fails; none has a default address; --soak and --watch record what happens.
"""

import io
import json
import os
import shutil
import sys
import threading
import time
from contextlib import redirect_stdout

import pytest

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
for d in ("hw", "sim"):
    sys.path.insert(0, os.path.join(ROOT, "tools", d))
import hwlib  # noqa: E402
import modbus_readonly  # noqa: E402
import opcua_readonly  # noqa: E402
import readonly_parity  # noqa: E402
import s7_readonly  # noqa: E402
import s7plus_readonly  # noqa: E402
import slc_readonly  # noqa: E402
from check_python_against_sim import Sim  # noqa: E402

for d in ("hw", "sim"):
    sys.path.remove(os.path.join(ROOT, "tools", d))

# the simulator is built with cargo; the release's wheel test legs have no Rust toolchain
needs_sim = pytest.mark.skipif(shutil.which("cargo") is None, reason="needs cargo to build ciplink-sim")

S7_CONFIG = {"s7plus": {
    "name": "PLC_Bench",
    "dbs": [{"name": "Line1", "number": 5, "members": {
        "Speed": {"type": "REAL", "value": 1.5}, "Count": {"type": "DINT", "value": 7},
        "Items": "ARRAY[1..20] OF UINT", "Hidden": {"type": "INT", "hmi_accessible": False}}}],
    "areas": {"M": {"Mode": {"type": "INT", "value": 3}}},
}}


class S7Sim(Sim):
    def __init__(self, config):
        super().__init__(config)
        assert self.proc.stdout.readline().startswith("fingerprint ")


def wait_for(condition, timeout=10.0):
    deadline = time.monotonic() + timeout
    while not condition():
        if time.monotonic() > deadline:
            return False
        time.sleep(0.01)
    return True


def summary(out):
    (run_dir,) = os.listdir(out)
    with open(os.path.join(out, run_dir, "summary.json")) as f:
        return run_dir, json.load(f)


def check_summary(data, family):
    assert data["family"] == family
    assert set(data["device"]) == {"vendor", "product_name", "product_code", "firmware"}
    assert data["ciplink_version"] and "git_commit" in data
    assert data["result"] == "pass" and all(s["ok"] and s["ms"] >= 0 for s in data["steps"])


class UaSim(Sim):
    """the simulator serving an OPC UA config; it prints its endpoint and namespace index after the address"""

    def __init__(self, config):
        super().__init__(config)
        self.url = self.proc.stdout.readline().split()[-1]
        self.ns = int(self.proc.stdout.readline().split()[-1])


@pytest.mark.parametrize("module", [readonly_parity, s7plus_readonly, modbus_readonly, slc_readonly, s7_readonly,
                                    opcua_readonly])
def test_the_address_is_required(module, capsys):
    with pytest.raises(SystemExit) as exit_:
        module.main(["--read", "N7:0"] if module in (modbus_readonly, slc_readonly, s7_readonly, opcua_readonly)
                    else [])
    assert exit_.value.code == 2 and "--address" in capsys.readouterr().err


@needs_sim
def test_s7plus_runner_with_soak(tmp_path):
    with S7Sim(S7_CONFIG) as sim:
        assert s7plus_readonly.main(["--address", sim.address, "--out", str(tmp_path), "--soak", "0.2"]) == 0
    run_dir, data = summary(tmp_path)
    assert run_dir.endswith("_s7-1500-cpu")
    check_summary(data, "Siemens S7-1500 / S7-1200")
    assert data["protocol"] == "S7comm-plus (TLS 1.3)"
    assert data["device"]["vendor"] == "Siemens" and data["device"]["firmware"]
    assert "PLC_Bench" not in json.dumps(data)  # never the PLC's name
    steps = {s["name"]: s for s in data["steps"]}
    assert list(steps) == ["connect", "cpu_info", "browse", "tag_list", "read_sample", "read_sample_again", "soak",
                           "close"]
    assert steps["tag_list"]["symbols"] >= 4 and steps["read_sample"]["tags"] >= 3
    soak = data["soak"]
    assert soak["cycles"] >= 1 and soak["errors"] == 0 and soak["disconnects"] == 0
    assert soak["latency_ms"]["min"] <= soak["latency_ms"]["max"]


@needs_sim
def test_modbus_runner_passes_and_fails(tmp_path):
    with Sim("example_modbus.json") as sim:
        address = f"tcp://{sim.address}"
        good = ["--address", address, "--out", str(tmp_path / "good"), "--read", "hr0{2}", "ir10{2}", "co0{3}", "di3"]
        assert modbus_readonly.main(good) == 0
        bad = ["--address", address, "--out", str(tmp_path / "bad"), "--read", "hr0", "hr500"]  # 500: a hole
        assert modbus_readonly.main(bad) == 1
    run_dir, data = summary(tmp_path / "good")
    assert run_dir.endswith("_ciplink-sim-modbus")
    check_summary(data, "Modbus")
    assert data["device"] == {"vendor": "ciplink", "product_name": "ciplink-sim Modbus", "product_code": "SIM-MB",
                              "firmware": "1.0"}
    _, data = summary(tmp_path / "bad")
    assert data["result"] == "fail"
    assert [s["name"] for s in data["steps"] if not s["ok"]] == ["read_ranges", "read_ranges_again"]


@needs_sim
def test_slc_runner(tmp_path):
    with Sim("example_slc.json") as sim:
        argv = ["--address", sim.address, "--out", str(tmp_path), "--read", "N7:0{5}", "F8:0", "B3:0", "ST9:0"]
        assert slc_readonly.main(argv) == 0
    run_dir, data = summary(tmp_path)
    check_summary(data, "SLC 500 / MicroLogix")
    assert data["protocol"] == "EtherNet/IP (PCCC)"
    assert data["device"]["product_name"] == "1747-L552/C D/16" and data["device"]["firmware"] == "3.1"
    assert "0051c505" not in json.dumps(data)  # never the serial number


@needs_sim
def test_s7_runner(tmp_path):
    with Sim("example_s7.json") as sim:
        argv = ["--address", sim.address, "--out", str(tmp_path), "--read", "DB1.DBD0:REAL", "MW10", "I0.1"]
        assert s7_readonly.main(argv) == 0
    run_dir, data = summary(tmp_path)
    check_summary(data, "Siemens S7 (classic)")
    assert data["device"] == {"vendor": "Siemens", "product_name": "CPU SIM-2 PN/DP",
                              "product_code": "6ES7 000-0SIM0-0AB0", "firmware": "V3.2.6"}
    assert data["steps"][1]["pdu_size"] == 480
    text = json.dumps(data)
    assert "SIM000000042" not in text and "Line_CPU" not in text and "Line_Station" not in text


@needs_sim
def test_opcua_runner_with_soak(tmp_path):
    with UaSim({"opcua": {"variables": [{"name": "Line1.Speed", "type": "Double", "value": 1.5},
                                        {"name": "Line1.Count", "type": "Int32", "value": 3}]}}) as sim:
        argv = ["--address", sim.url, "--out", str(tmp_path), "--soak", "0.2",
                "--read", f"ns={sim.ns};s=Line1.Speed", f"ns={sim.ns};s=Line1.Count"]
        assert opcua_readonly.main(argv) == 0
    _, data = summary(tmp_path)
    check_summary(data, "OPC UA")
    steps = {s["name"]: s for s in data["steps"]}
    assert list(steps) == ["connect", "build_info", "browse", "read_nodes", "read_nodes_again", "soak", "close"]
    assert data["soak"]["errors"] == 0


@needs_sim
def test_logix_parity_runner_with_soak(tmp_path):
    with Sim("example_controller.json") as sim:
        assert readonly_parity.main(["--address", sim.address, "--out", str(tmp_path), "--soak", "0.2"]) == 0
    _, data = summary(tmp_path)
    assert [s["name"] for s in data["steps"]][-3:] == ["soak_open", "soak", "soak_close"]
    assert data["soak"]["cycles"] >= 1 and data["soak"]["errors"] == 0


@needs_sim
def test_logix_parity_runner(tmp_path):
    with Sim("example_controller.json") as sim:
        assert readonly_parity.main(["--address", sim.address, "--out", str(tmp_path)]) == 0
    run_dir, data = summary(tmp_path)
    assert sorted(os.listdir(tmp_path / run_dir)) == ["ref.json", "report.json", "rust.json", "summary.json"]
    check_summary(data, "Logix")
    assert data["protocol"] == "EtherNet/IP (CIP)" and data["scope"] == "read-only parity with the reference driver"
    assert data["device"] == {"vendor": "Rockwell Automation/Allen-Bradley", "product_name": "1756-SIM/A",
                              "product_code": 166, "firmware": "33.11"}
    assert len(data["steps"]) == 23 and all(s["frames_identical"] for s in data["steps"])
    assert data["result_mismatches"] == 0 and data["known_differences"] > 0  # the controller's DWORD tags
    assert "c0ffee01" not in json.dumps(data) and "SimPLC" not in json.dumps(data)


def parity_summary(tmp_path, frames_identical=True, rust_error=None):
    step = {"step": "open", "frames": 1, "frames_identical": frames_identical, "result_mismatches": 0,
            "value_differences": 0, "known_differences": 0, "ref_wall_ms": 1.0, "rust_wall_ms": 1.0,
            "rust_error": rust_error}
    report = {"steps": [step], "frame_mismatch_steps": [] if frames_identical else [{"step": "open"}],
              "result_mismatches": 0, "value_only_differences": 0, "known_differences": 0}
    rust = {"steps": [{"name": "info", "value": {"product_name": "X"}}], "tag_count": 0, "frames_total": 1}
    with redirect_stdout(io.StringIO()):
        ok = readonly_parity.summarize(report, rust, str(tmp_path))
    return ok, summary(tmp_path)[1]["result"]


def test_parity_fails_on_a_frame_difference(tmp_path):
    assert parity_summary(tmp_path, frames_identical=False) == (False, "fail")


def test_parity_fails_when_the_package_raised(tmp_path):
    # an unreachable controller: both drivers raise the same way and send no frames, which must not pass
    assert parity_summary(tmp_path, rust_error="CommError: failed to open a connection") == (False, "fail")


class Watch:
    """a runner's --watch in a thread, its output captured, until hwlib.STOP"""

    def __init__(self, module, argv):
        self.out = io.StringIO()
        self.code = None
        hwlib.STOP.clear()

        def target():
            with redirect_stdout(self.out):
                self.code = module.main(argv)

        self.thread = threading.Thread(target=target)
        self.thread.start()

    def lines(self):
        return self.out.getvalue().splitlines()

    def stop(self):
        hwlib.STOP.set()
        self.thread.join(30)
        hwlib.STOP.clear()
        return self.code


@needs_sim
@pytest.mark.parametrize("runner", ["s7plus", "modbus", "slc", "s7", "logix"])
def test_watch_logs_a_dropped_link(runner, tmp_path):
    sim, module, extra = {
        "s7plus": (lambda: S7Sim(S7_CONFIG), s7plus_readonly, []),
        "modbus": (lambda: Sim("example_modbus.json"), modbus_readonly, ["--read", "hr0{2}"]),
        "slc": (lambda: Sim("example_slc.json"), slc_readonly, ["--read", "N7:0{2}"]),
        "s7": (lambda: Sim("example_s7.json"), s7_readonly, ["--read", "MW10"]),
        "logix": (lambda: Sim("example_controller.json"), readonly_parity, []),
    }[runner]
    with sim() as sim:
        address = f"tcp://{sim.address}" if runner == "modbus" else sim.address
        watch = Watch(module, ["--address", address, "--out", str(tmp_path), "--watch", "--interval", "0.05",
                               *extra])
        try:
            # the Logix runner first runs its parity comparison
            assert wait_for(lambda: any(line.endswith("read ok") or "read ok;" in line for line in watch.lines()),
                            timeout=120)
            sim.cmd("fault", fault={"close_connections": True})

            def recovered():
                events = [line.split("  ", 1)[-1] for line in watch.lines()]
                states = [e for e in events if e.startswith("read")]
                return ("disconnected" in " ".join(events) and any(e == "connected" for e in events)
                        and states[-1].startswith("read ok"))

            assert wait_for(recovered), watch.lines()
        finally:
            code = watch.stop()
    assert code == 0, watch.lines()
    _, data = summary(tmp_path)
    events = [e["event"] for e in data["watch"]["events"]]
    assert events[0] == "watch started" and events[-1] == "watch ended"
    assert any(e.startswith("disconnected") for e in events) and "connected" in events
    assert all(e["time"][:4].isdigit() for e in data["watch"]["events"])
