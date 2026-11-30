"""docs/hardware.md is generated from docs/hardware/results.jsonl, and append_result.py adds a run from a summary"""

import json
import os
import sys

import pytest

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
sys.path.insert(0, os.path.join(ROOT, "tools", "hw"))
import append_result  # noqa: E402
import gen_matrix  # noqa: E402

sys.path.remove(os.path.join(ROOT, "tools", "hw"))


def test_the_page_matches_the_results():
    with open(gen_matrix.PAGE, encoding="utf-8") as f:
        assert f.read() == gen_matrix.render(gen_matrix.load()), "run python tools/hw/gen_matrix.py"


def test_every_result_has_every_field():
    for result in gen_matrix.load():
        assert set(result) == set(gen_matrix.FIELDS)
        assert result["result"] in ("pass", "fail", "partial")


def test_append_a_summary(tmp_path):
    summary = {"date": "2026-12-01", "family": "Modbus", "protocol": "Modbus TCP",
               "device": {"vendor": "V", "product_name": "Meter 1", "product_code": "M1", "firmware": "2.0"},
               "ciplink_version": "0.4.0", "git_commit": "abc", "result": "pass",
               "steps": [{"name": "connect", "ok": True}, {"name": "soak", "ok": True}],
               "soak": {"seconds": 60.0, "cycles": 100, "errors": 0, "disconnects": 0, "reconnects": 0,
                        "latency_ms": {"min": 1.0, "avg": 2.0, "p95": 3.0, "max": 4.0}}}
    path = tmp_path / "summary.json"
    path.write_text(json.dumps(summary))
    results = tmp_path / "results.jsonl"
    assert append_result.main([str(path), "--results", str(results), "--model", "Meter 1"]) == 0
    (line,) = gen_matrix.load(str(results))
    assert line == {"date": "2026-12-01", "family": "Modbus", "model": "Meter 1", "firmware": "2.0",
                    "protocol": "Modbus TCP", "ciplink_version": "0.4.0", "scope": "read-only: connect, soak",
                    "result": "pass", "notes": "soak 60 s: 100 cycles, 0 errors, 0 disconnects, 0 reconnects, "
                                               "latency 2.0 ms average, 3.0 ms p95, 4.0 ms max."}
    page = gen_matrix.render([line])
    assert "| Modbus | Meter 1 | 2.0 | Modbus TCP |" in page
    assert "Modbus TCP devices" not in page  # the only Modbus TCP row: any Modbus TCP result covers it


def test_a_result_covers_its_supported_row():
    def row(family, model, protocol):
        return {"date": "2026-12-01", "family": family, "model": model, "firmware": "1", "protocol": protocol,
                "ciplink_version": "0.4.0", "scope": "", "result": "pass", "notes": ""}

    untested = gen_matrix.render([row("SLC 500 / MicroLogix", "SLC 500 5/05", "EtherNet/IP (PCCC)"),
                                  row("Logix", "ControlLogix 5580", "EtherNet/IP (CIP)")]).split("## No hardware")[1]
    assert "| SLC 500 |" not in untested and "| MicroLogix |" in untested
    assert "| ControlLogix |" not in untested and "| CompactLogix |" in untested
    assert "| CIP |" in untested  # a Logix result is not a generic CIP device


def test_append_needs_a_model(tmp_path, capsys):
    with pytest.raises(SystemExit):
        append_result.main([str(tmp_path / "summary.json")])
    assert "--model" in capsys.readouterr().err
