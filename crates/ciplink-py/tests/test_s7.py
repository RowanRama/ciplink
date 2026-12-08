"""
S7Driver (classic S7comm) against the S7 simulator (ciplink-sim with tools/sim/example_s7.json) on 127.0.0.1: reads
and writes of every area, asyncio, subscriptions, connection events, CPU identity and errors.  Values are checked
against the simulator's raw bytes, which it encodes on its own.
"""

import asyncio
import os
import struct
import sys
import time

import pytest

from conftest import REPO

sys.path.insert(0, os.path.join(REPO, "tools", "sim"))
from check_python_against_sim import Sim  # noqa: E402

sys.path.remove(os.path.join(REPO, "tools", "sim"))

from ciplink import (  # noqa: E402
    CommError, ConnectionEvent, ErrorKind, S7Driver, Subscription, Tag,
)


def wait_for(condition, timeout=5.0):
    deadline = time.monotonic() + timeout
    while not condition():
        if time.monotonic() > deadline:
            return False
        time.sleep(0.01)
    return True


@pytest.fixture(scope="module")
def sim():
    with Sim("example_s7.json") as sim:
        yield sim


@pytest.fixture
def plc(sim):
    sim.cmd("clear_faults")
    with S7Driver(sim.address) as plc:
        yield plc


def test_open_info_and_settings(sim, plc):
    assert plc.connected and plc.connection_state == "connected"
    assert plc.pdu_size == 480
    info = plc.get_plc_info()
    assert info == {"order_number": "6ES7 000-0SIM0-0AB0", "firmware": "V3.2.6", "module_type": "CPU SIM-2 PN/DP",
                    "module_name": "Line_CPU", "station_name": "Line_Station", "serial_number": "S C-SIM000000042",
                    "pdu_size": 480}
    assert "S7Driver" in str(plc) and repr(plc) == f"S7Driver(path={sim.address!r})"
    assert plc.socket_timeout == 5.0
    plc.socket_timeout = 2.0
    assert plc.socket_timeout == 2.0
    with pytest.raises(ValueError):
        plc.socket_timeout = 0


def test_reads_of_every_area(plc):
    r = plc.read("DB1.DBD0:REAL", "DB1.DBW4:INT", "DB1.DBB6:STRING[10]", "DB1.DBX20.0", "MW10", "I0.1", "DB1.DBD0")
    assert [t.value for t in r] == [1.5, -300, "abc", True, 7, True, 0x3FC00000]
    assert [t.type for t in r] == ["REAL", "INT", "STRING[10]", "BOOL", "WORD", "BOOL", "DWORD"]
    assert plc.read("%MW10") == Tag("%MW10", 7, "WORD", None)


def test_writes_land_as_the_simulator_encodes_them(sim, plc):
    sim.cmd("set_bytes", area="DB", db=1, start=60, values=[8])  # the STRING's max length, which a write keeps
    w = plc.write(("DB1.DBD40:REAL", -2.5), ("DB1.DBW44:INT{3}", [1, 2, -1]), ("Q0.3", True), ("C2", 123),
                  ("DB1.DBB60:STRING[8]", "hi"))
    assert all(t.error is None for t in w), w
    assert bytes(sim.cmd("bytes", area="DB", db=1, start=40, count=4)) == struct.pack(">f", -2.5)
    assert bytes(sim.cmd("bytes", area="DB", db=1, start=44, count=6)) == struct.pack(">hhh", 1, 2, -1)
    assert sim.cmd("bytes", area="Q", start=0, count=1) == [0b1000]
    assert sim.cmd("bytes", area="C", start=4, count=2) == [0x01, 0x23]
    assert sim.cmd("bytes", area="DB", db=1, start=60, count=4) == [8, 2, ord("h"), ord("i")]
    assert plc.write("MW12", 9) == Tag("MW12", 9, "WORD", None)
    sim.cmd("set_bytes", area="T", start=6, values=[0x10, 0x25])
    assert plc.read("T3").value == 2500


def test_errors_are_per_tag(sim, plc):
    sim.cmd("fault", fault={"item_error": {"area": "DB", "db": 3, "code": 3}})
    r = plc.read("DB9.DBW0", "DB3.DBW0", "MW10", "not an address")
    assert r[0].error.kind == ErrorKind.NOT_FOUND
    assert r[1].error.kind == ErrorKind.ACCESS
    assert r[2].value == 7
    assert r[3].error.kind == ErrorKind.BAD_REQUEST
    w = plc.write(("MW10", "x"), ("MW14", 70000))
    assert w[0].error.kind == ErrorKind.BAD_VALUE and w[1].error.kind == ErrorKind.BAD_VALUE


def test_a_value_no_tag_takes_fails_only_its_tag(sim, plc):
    w = plc.write(("DB1.DBW52:INT", 9), ("DB1.DBW54:INT", None), ("DB1.DBW56:INT", [None]))
    assert w[0].error is None and w[0].value == 9
    assert [t.error.kind for t in w[1:]] == [ErrorKind.BAD_VALUE] * 2 and w[1].tag == "DB1.DBW54:INT"
    assert "NoneType" in w[1].error
    assert bytes(sim.cmd("bytes", area="DB", db=1, start=52, count=2)) == struct.pack(">h", 9)

    async def main():
        return await plc.write_async(("DB1.DBW54:INT", None), ("DB1.DBW52:INT", 10))

    none, ten = asyncio.run(main())
    assert none.error.kind == ErrorKind.BAD_VALUE and ten == Tag("DB1.DBW52:INT", 10, "INT", None)
    assert plc.write("DB1.DBW54:INT", None).error.kind == ErrorKind.BAD_VALUE  # nothing else to send


@pytest.mark.parametrize("kwargs", [
    {"pdu_size": 0}, {"pdu_size": 63}, {"pdu_size": 70000}, {"local_tsap": -1}, {"remote_tsap": 0x10000},
    {"rack": 8}, {"slot": -1}, {"connection_type": 256}, {"socket_timeout": None}, {"socket_timeout": 0},
    {"max_queue": 0}, {"max_queue": -1},
])
def test_bad_arguments_are_value_errors(kwargs):
    with pytest.raises(ValueError):
        S7Driver("127.0.0.1", **kwargs)


def test_wrong_argument_types_are_type_errors(sim, plc):
    with pytest.raises(TypeError):
        plc.read(["MW10", "MW12"])
    with pytest.raises(ValueError):
        plc.socket_timeout = None
    with pytest.raises(ValueError):
        plc.subscribe("MW10", deadband=-1)


def test_async_reads_and_writes(plc):
    async def main():
        w = await plc.write_async("DB1.DBD48:DINT", -7)
        one, two = await asyncio.gather(plc.read_async("DB1.DBD48:DINT"), plc.read_async("MW10", "DB1.DBD0:REAL"))
        return w, one, two, await plc.read_async()

    w, one, two, none = asyncio.run(main())
    assert w == Tag("DB1.DBD48:DINT", -7, "DINT", None)
    assert one.value == -7
    assert [t.value for t in two] == [7, 1.5]
    assert none == []


def test_subscription_delivers_changes(sim, plc):
    with plc.subscribe("MW20", interval=0.05) as sub:
        assert isinstance(sub, Subscription)
        assert sub.recv(5)[0].value == 0
        sim.cmd("set_bytes", area="M", start=20, values=[0, 42])
        assert [(t.tag, t.value) for t in sub.recv(5)] == [("MW20", 42)]
    assert sub.closed


def test_connection_events_and_reconnect(sim):
    events = []
    with S7Driver(sim.address, keep_alive=0.05) as plc:
        plc.on_connection(events.append)
        sim.cmd("fault", fault={"close_connections": True})
        assert wait_for(lambda: [e.event for e in events][-1:] == ["connected"] and len(events) >= 2)
        assert all(isinstance(e, ConnectionEvent) for e in events)
        assert events[0].event == "disconnected"
        assert plc.read("MW10").value == 7
        assert plc.stats()["reconnects"] >= 1
    assert plc.connection_state == "closed"


def test_refused_connection_and_closed_driver(sim):
    sim.cmd("fault", fault={"refuse_connections": True})
    try:
        plc = S7Driver(sim.address, reconnect=False)
        assert plc.open() is False
        with pytest.raises(CommError, match="rack and slot"):
            with S7Driver(sim.address, reconnect=False):
                pass
    finally:
        sim.cmd("clear_faults")
    plc = S7Driver(sim.address, reconnect=False)
    with pytest.raises(CommError):
        plc.read("MW10")
    with pytest.raises(ValueError):
        S7Driver(sim.address, socket_timeout=0)
