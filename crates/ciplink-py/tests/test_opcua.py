"""
OpcUaDriver against the OPC UA simulator (ciplink-sim with an ``"opcua"`` config) on 127.0.0.1: read and write
shapes, browse, identities, a signed and encrypted channel, asyncio, subscriptions, reconnect and errors.  Every node
name here is invented.
"""

import asyncio
import os
import sys
import time

import pytest

from conftest import REPO

sys.path.insert(0, os.path.join(REPO, "tools", "sim"))
from check_python_against_sim import Sim  # noqa: E402

sys.path.remove(os.path.join(REPO, "tools", "sim"))

from ciplink import CommError, ConnectionEvent, ErrorKind, OpcUaDriver, RequestError, Subscription, Tag  # noqa: E402

CONFIG = {"opcua": {
    "users": {"operator": "secret"},
    "variables": [
        {"name": "Line1.Speed", "type": "Double", "value": 1.5},
        {"name": "Line1.Count", "type": "Int32", "value": -300},
        {"name": "Line1.Running", "type": "Boolean", "value": True},
        {"name": "Line1.Name", "type": "String", "value": "Mix1"},
        {"name": "Line1.Recipe", "type": "Int16", "value": [1, 2, 3]},
        {"name": "Line1.Locked", "type": "UInt16", "value": 7, "writable": False},
        {"name": "Line1.Raw", "type": "ByteString", "value": "00ab"},
    ],
}}


class UaSim(Sim):
    """the simulator serving an OPC UA config; it prints its endpoint and namespace index after the address"""

    def __init__(self, config):
        super().__init__(config)
        self.url = self.proc.stdout.readline().split()[-1]
        self.ns = int(self.proc.stdout.readline().split()[-1])

    def node(self, name):
        return f"ns={self.ns};s={name}"


def wait_for(condition, timeout=10.0):
    deadline = time.monotonic() + timeout
    while not condition():
        if time.monotonic() > deadline:
            return False
        time.sleep(0.01)
    return True


@pytest.fixture(scope="module")
def sim():
    with UaSim(CONFIG) as sim:
        yield sim


@pytest.fixture
def ua(sim):
    sim.cmd("clear_faults")
    with OpcUaDriver(sim.url, timeout=5.0) as ua:
        yield ua


def test_read_shapes_and_errors(sim, ua):
    assert ua.connected and ua.url == sim.url
    speed = ua.read(sim.node("Line1.Speed"))
    assert isinstance(speed, Tag) and speed.type == "Double" and isinstance(speed.value, float)
    tags = ua.read(sim.node("Line1.Recipe"), sim.node("Line1.Raw"), sim.node("No.Such"), "bad id",
                   "nsu=urn:ciplink:sim;s=Line1.Running")
    assert (tags[0].value, tags[0].type) == ([1, 2, 3], "Int16[3]")
    assert tags[1].value == b"\x00\xab"
    assert tags[2].error.kind == ErrorKind.NOT_FOUND
    assert tags[3].error.kind == ErrorKind.BAD_REQUEST
    assert tags[4].value is True
    assert ua.read("i=2259").value == 0  # the server state: Running


def test_write_shapes_and_errors(sim, ua):
    count = sim.node("Line1.Count")
    assert ua.write(count, 42).error is None
    assert sim.cmd("value", name="Line1.Count") == 42
    tags = ua.write((sim.node("Line1.Name"), "Mix2"), (sim.node("Line1.Recipe"), [4, 5, 6]),
                    (count, 1 << 40), (sim.node("Line1.Locked"), 1), (sim.node("Line1.Name"), 5))
    assert [t.error and t.error.kind for t in tags] == [
        None, None, ErrorKind.BAD_VALUE, ErrorKind.ACCESS, ErrorKind.BAD_VALUE]
    assert sim.cmd("value", name="Line1.Recipe") == [4, 5, 6]
    assert ua.read(sim.node("Line1.Name")).value == "Mix2"


def test_browse(sim, ua):
    objects = ua.browse()
    line1 = next(n for n in objects if n["browse_name"] == "Line1")
    assert line1 == {"node_id": sim.node("Line1"), "browse_name": "Line1", "display_name": "Line1",
                     "node_class": "Object", "data_type": None}
    types = {n["browse_name"]: n["data_type"] for n in ua.browse(line1["node_id"])}
    assert types["Speed"] == "Double" and types["Recipe"] == "Int16[]"
    with pytest.raises(RequestError):
        ua.browse("ns=2;s=No.Such")


def test_identities_and_security(sim):
    with OpcUaDriver(sim.url, username="operator", password="secret", security_policy="Basic256Sha256",
                     security_mode="SignAndEncrypt", trust_server_certs=True, reconnect=False) as ua:
        assert ua.read(sim.node("Line1.Running")).value is True
    with pytest.raises(CommError):
        with OpcUaDriver(sim.url, username="operator", password="wrong", reconnect=False):
            pass
    with pytest.raises(RequestError):
        OpcUaDriver(sim.url, security_mode="Loud")
    with pytest.raises(RequestError):
        OpcUaDriver("192.0.2.1:4840")


def test_async_reads_and_writes(sim, ua):
    async def main():
        w = await ua.write_async(sim.node("Line1.Count"), 7)
        one, two = await asyncio.gather(ua.read_async(sim.node("Line1.Count")),
                                        ua.read_async(sim.node("Line1.Running")))
        return w, one, two

    w, one, two = asyncio.run(main())
    assert w.error is None and one.value == 7 and two.value is True


def test_subscription_delivers_changes(sim, ua):
    count = sim.node("Line1.Count")
    ua.write(count, 5)
    with ua.subscribe(count, sim.node("Line1.Running"), interval=0.05) as sub:
        assert isinstance(sub, Subscription)
        seen = {}
        assert wait_for(lambda: [seen.update({t.tag: t.value}) for t in (sub.recv(0.1) or [])] is not None
                        and len(seen) == 2)
        assert seen == {count: 5, sim.node("Line1.Running"): True}
        sim.cmd("set", name="Line1.Count", value=6)
        changed = sub.recv(10)
        assert [(t.tag, t.value) for t in changed] == [(count, 6)]
    assert sub.closed


def test_connection_events_and_reconnect(sim):
    events = []
    with OpcUaDriver(sim.url, timeout=5.0) as ua:
        ua.on_connection(events.append)
        sim.cmd("fault", fault={"close_connections": True})
        # with no request made, the state follows the library: disconnected, then connected again
        assert wait_for(lambda: any(e.event == "disconnected" for e in events))
        assert wait_for(lambda: [e.event for e in events].count("connected") >= 1
                        and _after(events, "disconnected", "connected"))
        assert all(isinstance(e, ConnectionEvent) for e in events)
        assert ua.connection_state == "connected"
        assert wait_for(lambda: _reads(ua, sim))
    assert ua.connection_state == "closed"


def _after(events, first, then):
    names = [e.event for e in events]
    return first in names and then in names[names.index(first):]


def _reads(ua, sim):
    try:
        return ua.read(sim.node("Line1.Running")).value is True
    except CommError:
        return False
