"""
ciplink.sim: a simulated Logix controller served from this process, its requests answered by a host loop on a
thread of its own against a byte image the test owns, and a ciplink LogixDriver as the client.
"""

import struct
import threading
import time

import pytest

from ciplink import CIPDriver, CommError, LogixDriver
from ciplink.sim import MAJOR_FAULT, REMOTE_PROGRAM, REMOTE_RUN, LogixSim

BIG = 2000  # DINTs: 8000 bytes, more than one reply holds

CONFIG = {
    "memory_len": 8192,
    "identity": {"product_name": "1756-L85E/B", "product_code": 168, "revision": [36, 11]},
    "types": [
        {
            # an explicit layout, not the one the Logix rules would give (LINT at 4, a bit host at 12, REAL at 13)
            "name": "Point",
            "size": 20,
            "members": [
                {"name": "x", "type": "DINT", "offset": 0},
                {"name": "big", "type": "LINT", "offset": 4},
                {"name": "ZZZZZZZZZZPoint3", "type": "SINT", "offset": 12, "hidden": True},
                {"name": "on", "type": "BOOL", "offset": 12, "bit": 0},
                {"name": "y", "type": "REAL", "offset": 13},
            ],
        }
    ],
    "tags": [
        {"name": "word", "type": "DINT", "at": 0},
        {"name": "flag", "type": "BOOL", "at": 4, "bit": 5},
        {"name": "level", "type": "REAL", "at": 8},
        {"name": "limit", "type": "DINT", "at": 12, "external_access": "Read Only"},
        {"name": "pt", "type": "Point", "at": 16},
        {"name": "big", "type": "DINT", "dims": [BIG], "at": 128},
    ],
    "programs": [{"name": "MainProgram", "tags": [{"name": "local", "type": "INT", "at": 40}]}],
}


class Host:
    """A host: the simulator served on a free loopback port, answered from ``image`` by a loop on a thread"""

    def __init__(self, config=CONFIG):
        self.sim = LogixSim(config)
        self.image = bytearray(self.sim.memory_len)
        self.lock = threading.Lock()  # held while the image is serviced or the test changes it
        self.writes, self.clock_sets = [], []
        self.running = True
        host, port = self.sim.serve("127.0.0.1", 0)
        self.address = f"{host}:{port}"
        self.thread = threading.Thread(target=self.loop, daemon=True)
        self.thread.start()

    def loop(self):
        while self.running:
            if self.sim.wait_pending(0.05):
                with self.lock:
                    done = self.sim.service(self.image)
                self.writes += done["writes"]
                if done["clock_set_us"] is not None:
                    self.clock_sets.append(done["clock_set_us"])

    def close(self):
        self.running = False
        self.thread.join()
        self.sim.stop()


@pytest.fixture
def host():
    host = Host()
    yield host
    host.close()


@pytest.fixture
def plc(host):
    with LogixDriver(host.address) as plc:
        yield plc


def test_layout_and_placement_are_reported():
    with LogixSim(CONFIG) as sim:
        assert sim.memory_len == 8192
        assert sim.tag_region("word") == (0, 4, None)
        assert sim.tag_region("flag") == (4, 1, 5)
        assert sim.tag_region("big") == (128, 4 * BIG, None)
        assert sim.tag_region("local", "MainProgram") == (40, 2, None)
        assert sim.tag_region("missing") is None
        point = sim.type_layout("point")
        assert (point["name"], point["size"]) == ("Point", 20)
        members = {m["name"]: (m["offset"], m["bit"], m["data_type"], m["hidden"]) for m in point["members"]}
        assert members["big"] == (4, None, "LINT", False)
        assert members["on"] == (12, 0, "BOOL", False)
        assert members["ZZZZZZZZZZPoint3"][3] is True
        assert sim.type_layout("NOPE") is None
        assert sim.deferred and not sim.pending() and sim.address is None


def test_a_client_browses_tags_udts_and_program_tags(host, plc):
    tags = plc.tags
    assert {"word", "flag", "level", "limit", "pt", "big", "Program:MainProgram.local"} <= tags.keys()
    point = tags["pt"]["data_type"]
    assert point["name"] == "Point" and point["template"]["structure_size"] == 20
    assert point["attributes"] == ["x", "big", "on", "y"]
    assert tags["big"]["dimensions"][0] == BIG
    assert tags["limit"]["external_access"] == "Read Only"


def test_reads_come_from_the_hosts_image(host, plc):
    with host.lock:
        struct.pack_into("<i", host.image, 0, -5)
        host.image[4] = 1 << 5
        struct.pack_into("<f", host.image, 8, 2.5)
        struct.pack_into("<iqBf", host.image, 16, 11, 2 ** 40, 1, 0.5)
        struct.pack_into("<h", host.image, 40, -300)
    before = host.sim.requests
    tags = plc.read("word", "flag", "level", "pt", "Program:MainProgram.local")
    assert host.sim.requests - before == 1  # one Multiple Service Packet
    assert [t.value for t in tags] == [-5, True, 2.5, {"x": 11, "big": 2 ** 40, "on": True, "y": 0.5}, -300]
    assert all(t.error is None for t in tags)


def test_writes_change_the_image_and_report_their_ranges(host, plc):
    host.image[4] = 0xFF ^ (1 << 5)
    results = plc.write(("word", 7), ("flag", True), ("pt.y", 1.5), ("Program:MainProgram.local", 9))
    assert [r.error for r in results] == [None] * 4
    with host.lock:
        assert struct.unpack_from("<i", host.image, 0)[0] == 7
        assert host.image[4] == 0xFF  # only bit 5 changed
        assert struct.unpack_from("<f", host.image, 29)[0] == 1.5
        assert struct.unpack_from("<h", host.image, 40)[0] == 9
    assert sorted(set(host.writes)) == [(0, 4), (4, 1), (29, 4), (40, 2)]
    assert plc.read("pt.y").value == 1.5


def test_a_large_array_is_read_and_written_in_fragments(host, plc):
    with host.lock:
        struct.pack_into(f"<{BIG}i", host.image, 128, *range(BIG))
    before = host.sim.requests
    tag = plc.read(f"big{{{BIG}}}")
    assert tag.error is None and tag.value == list(range(BIG))
    assert host.sim.requests - before >= 2  # 8000 bytes do not fit one reply
    assert plc.write(f"big{{{BIG}}}", [-i for i in range(BIG)]).error is None
    with host.lock:
        assert list(struct.unpack_from(f"<{BIG}i", host.image, 128)) == [-i for i in range(BIG)]
    covered = set()
    for offset, length in host.writes:
        covered.update(range(offset, offset + length))
    assert covered == set(range(128, 128 + 4 * BIG))


def test_a_read_only_tag_is_read_but_not_written(host, plc):
    struct.pack_into("<i", host.image, 12, 42)
    assert plc.read("limit").value == 42
    assert plc.write("limit", 1).error is not None
    assert struct.unpack_from("<i", host.image, 12)[0] == 42
    assert host.writes == []


def test_the_identity_status_is_what_clients_see(host, plc):
    host.sim.set_identity_status(*REMOTE_PROGRAM)
    assert plc.get_plc_info()["keyswitch"] == "REMOTE PROG"
    host.sim.set_identity_status(*REMOTE_RUN)
    assert plc.get_plc_info()["keyswitch"] == "REMOTE RUN"
    host.sim.set_identity_status(*MAJOR_FAULT)
    identity = CIPDriver.list_identity(host.address)
    assert identity["product_name"] == "1756-L85E/B"
    assert identity["state"] == 4
    assert identity["status"] == struct.pack("<H", MAJOR_FAULT[0])


def test_the_clock_is_the_hosts_and_a_clock_set_reaches_it(host, plc):
    host.sim.set_clock_us(1_700_000_000_000_000)
    assert host.sim.clock_us == 1_700_000_000_000_000
    assert plc.get_plc_time().value["microseconds"] == 1_700_000_000_000_000
    assert plc.set_plc_time(1_800_000_000_000_000).error is None
    assert host.clock_sets == [1_800_000_000_000_000]
    host.sim.set_clock_us(None)
    assert host.sim.clock_us > 1_700_000_000_000_000


def test_wait_pending_wakes_on_a_request_and_times_out_otherwise():
    with LogixSim(CONFIG) as sim:
        host, port = sim.serve("127.0.0.1", 0)
        start = time.perf_counter()
        assert sim.wait_pending(0.1) is False
        assert time.perf_counter() - start >= 0.09
        found = []
        client = threading.Thread(target=lambda: found.append(CIPDriver.list_identity(f"{host}:{port}")))
        client.start()
        start = time.perf_counter()
        assert sim.wait_pending(5.0) is True
        assert time.perf_counter() - start < 2.0
        assert sim.pending()
        image = bytearray(sim.memory_len)
        served = 0
        while client.is_alive():  # register session, ListIdentity, unregister
            if sim.wait_pending(0.05):
                served += sim.service(image)["requests"]
        assert served == 3
        assert found[0]["product_name"] == "1756-L85E/B"
        sim.deferred = False
        start = time.perf_counter()
        assert sim.wait_pending(5.0) is False  # not deferred: nothing will ever wait
        assert time.perf_counter() - start < 1.0


def test_stop_never_answers_from_the_simulators_own_memory():
    host = Host()
    host.sim.set_value("word", 99)  # the simulator's own memory, never the host's image
    struct.pack_into("<i", host.image, 0, 5)
    plc = LogixDriver(host.address, socket_timeout=3.0, reconnect=False)
    plc.open()
    try:
        assert plc.read("word").value == 5
        host.running = False  # the host stops servicing
        host.thread.join()
        outcome = []

        def read():
            try:
                outcome.append(plc.read("word"))
            except CommError as err:
                outcome.append(err)

        client = threading.Thread(target=read)
        client.start()
        assert host.sim.wait_pending(5.0)
        host.sim.stop()
        client.join()
        assert host.sim.address is None and not host.sim.pending()
        result = outcome[0]
        assert isinstance(result, CommError) or result.error is not None, result
        with pytest.raises(RuntimeError):
            host.sim.serve("127.0.0.1", 0)
    finally:
        plc.close()


def test_bad_images_configs_and_faults_are_refused():
    with LogixSim(CONFIG, deferred=False) as sim:
        with pytest.raises(ValueError):
            sim.service(bytearray(3))
        with pytest.raises(TypeError):
            sim.service(bytes(sim.memory_len))
        with pytest.raises(ValueError):
            sim.inject({"no_such_fault": 1})
        with pytest.raises(ValueError):
            sim.value("missing")
        sim.service(memoryview(bytearray(sim.memory_len)))  # any writable buffer
        sim.set_value("pt", {"x": 3})
        assert sim.value("pt.x") == 3
        address = sim.serve("127.0.0.1", 0)
        with pytest.raises(RuntimeError):
            sim.serve("127.0.0.1", 0)
        with pytest.raises(OSError):
            LogixSim(CONFIG).serve(*address)
        sim.inject({"tag_status": {"tag": "word", "status": 4}})
        with LogixDriver(f"{address[0]}:{address[1]}") as plc:
            assert plc.read("word").error is not None
            sim.clear_faults()
            assert plc.read("word").value == 0
    with pytest.raises(ValueError):
        LogixSim({"kind": "slc"})
    with pytest.raises(ValueError):
        LogixSim({"tags": [{"name": "x", "type": "NOPE"}]})
