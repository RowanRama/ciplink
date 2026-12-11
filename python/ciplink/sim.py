"""
A simulated Logix controller served from Python: ciplink's simulator (``ciplink-sim``) on the network, its requests
answered against a byte image of controller memory that the Python host owns.  It is for hosts that emulate a
controller (their own tag storage and logic) and want HMI and tag clients to see it as a ControlLogix: the simulator
speaks EtherNet/IP and CIP (browse, templates, read, write, fragments, Multiple Service Packet, the clock, identity),
the host decides what the bytes are and when requests are answered.

The config is the simulator's Logix JSON (``docs/simulator.md``): identity, types (an explicit layout when a type
gives ``size`` and each member its ``offset``), tags placed in memory with ``at`` (and ``bit``), programs and
``memory_len``.  Nothing else in the package imports this module.

Deferred (the default), every TCP request waits until the host calls :meth:`LogixSim.service`, so the host answers
between its own scans and a client never sees half a scan::

    from ciplink.sim import LogixSim

    with LogixSim(config) as sim:
        host, port = sim.serve("127.0.0.1", 44818)
        image = bytearray(sim.memory_len)
        while running:
            if sim.wait_pending(0.05):
                encode_tags_into(image)
                done = sim.service(image)
                for offset, length in done["writes"]:
                    decode_into_tags(image, offset, length)

Threads: network clients are served on the simulator's own threads.  ``service`` and ``wait_pending`` release the
GIL, so other Python threads run meanwhile; the host must not touch ``image`` from another thread during
``service``.  A client in the same process (``ciplink.LogixDriver``) must run on another thread than the one calling
``service``.  The host must call ``service`` more often than its clients' timeouts (5 s for ciplink and pycomm3).
"""

import json
import os
from typing import Any, Dict, Optional, Tuple, Union

try:
    from ._core import LogixSim as _LogixSim
except ImportError as err:  # pragma: no cover - a build without the sim feature
    raise ImportError("ciplink.sim needs a ciplink build with the 'sim' feature (the published wheels have it)") from err

__all__ = ["LogixSim", "REMOTE_RUN", "REMOTE_PROGRAM", "MAJOR_FAULT"]

#: Identity status words and ListIdentity states of a controller, as ``set_identity_status`` takes them
REMOTE_RUN = (0x3060, 3)
REMOTE_PROGRAM = (0x3070, 3)
MAJOR_FAULT = (0x3450, 4)


class LogixSim:
    """
    A simulated Logix controller, until :meth:`stop` (or the end of a ``with`` block).

    ``config`` is the simulator's Logix config: a dict, JSON text (a string starting with ``{``) or the path of a
    JSON file.  ``deferred`` (default True) makes every request wait for :meth:`service`; with False, requests are
    answered at once from the simulator's own memory (see :meth:`value` and :meth:`set_value`).

    Errors: a bad config, value or argument raises ValueError, a port that cannot be bound OSError, ``serve``
    after :meth:`stop` RuntimeError.
    """

    def __init__(self, config: Union[Dict[str, Any], str, "os.PathLike[str]"], *, deferred: bool = True):
        if isinstance(config, dict):
            self._sim = _LogixSim(json.dumps(config), None, deferred)
        elif isinstance(config, str) and config.lstrip().startswith("{"):
            self._sim = _LogixSim(config, None, deferred)
        else:
            self._sim = _LogixSim(None, os.fspath(config), deferred)

    # ------------------------------------------------------------------------------------------- network face

    def serve(self, host: str = "127.0.0.1", port: int = 44818, udp: bool = False) -> Tuple[str, int]:
        """
        Serves EtherNet/IP over TCP on ``host:port`` (port 0: a free one) and returns the bound (host, port).  With
        ``udp``, ListIdentity is also answered over UDP on the same address and port (for browsers and discovery),
        at once, even when deferred.  The default host is the loopback: serving on another interface is a choice.
        ListIdentity reports the config's ``identity.ip_address``, not the socket's.
        """
        return self._sim.serve(host, port, udp)

    @property
    def address(self) -> Optional[Tuple[str, int]]:
        """(host, port) served on, None before :meth:`serve` and after :meth:`stop`"""
        return self._sim.address

    def stop(self) -> None:
        """
        Stops for good: every request waiting for :meth:`service` is dropped unanswered and its connection closed,
        later requests too, and the servers stop.  No client is ever answered from the simulator's own memory once
        a host that lends its image stops (as switching ``deferred`` off would).  A second call does nothing.
        """
        self._sim.stop()

    def __enter__(self) -> "LogixSim":
        return self

    def __exit__(self, *exc: Any) -> None:
        self.stop()

    # ---------------------------------------------------------------------------------------- memory and layout

    @property
    def memory_len(self) -> int:
        """Bytes of controller memory: the length of the image :meth:`service` takes"""
        return self._sim.memory_len

    def tag_region(self, name: str, program: Optional[str] = None) -> Optional[Tuple[int, int, Optional[int]]]:
        """(offset, length, bit) of a tag's bytes in controller memory (``bit`` for a BOOL placed with one), None if
        there is no such tag; ``program`` for a program-scoped tag"""
        return self._sim.tag_region(name, program)

    def type_layout(self, name: str) -> Optional[Dict[str, Any]]:
        """
        The layout of a structure type as the simulator stores it, None if there is none:
        ``{"name", "template_id", "size", "members": [{"name", "offset", "bit", "data_type", "dim", "hidden"}]}``,
        hidden members (bit hosts) included.  To check a placement against the host's own layout.
        """
        return self._sim.type_layout(name)

    # ---------------------------------------------------------------------------------------- deferred service

    @property
    def deferred(self) -> bool:
        """Requests wait for :meth:`service`.  Switching it off answers those waiting from the simulator's own
        memory; a host that lends its image ends with :meth:`stop` instead."""
        return self._sim.deferred

    @deferred.setter
    def deferred(self, on: bool) -> None:
        self._sim.deferred = on

    def pending(self) -> bool:
        """Some request waits for :meth:`service`"""
        return self._sim.pending()

    def wait_pending(self, timeout: Optional[float] = None) -> bool:
        """Waits up to ``timeout`` seconds (None: no limit) until some request waits for :meth:`service`, and says
        whether one does; False at once when not deferred or stopped.  Releases the GIL; Ctrl+C gets through."""
        return self._sim.wait_pending(timeout)

    def service(self, image: Any = None, max_frames: Optional[int] = None) -> Dict[str, Any]:
        """
        Answers up to ``max_frames`` waiting requests (None: all), oldest first, and returns
        ``{"requests": n, "writes": [(offset, length), ...], "clock_set_us": us or None}``.

        ``image`` is the controller memory: a writable C-contiguous buffer (``bytearray``, ``memoryview``, a numpy
        array, ``mmap``) of exactly :attr:`memory_len` bytes.  Requests read it, and the ranges they wrote are
        copied back into it; nothing else in it changes.  ``writes`` lists those ranges in order (a range can
        repeat).  ``clock_set_us`` is the last clock a client set (µs since 1970 UTC), for the host's own clock.
        None answers from the simulator's own memory.  The GIL is released while requests are answered.
        """
        return self._sim.service(image, max_frames)

    # ---------------------------------------------------------------------------------------- controller state

    def set_identity_status(self, status: int, state: int) -> None:
        """Sets the identity status word (mode and fault bits) and the ListIdentity state byte, e.g.
        ``sim.set_identity_status(*REMOTE_RUN)``; see ``REMOTE_PROGRAM`` and ``MAJOR_FAULT`` too"""
        self._sim.set_identity_status(status, state)

    def set_clock_us(self, us: Optional[int]) -> None:
        """Fixes the controller clock that clients read at ``us`` microseconds since 1970 UTC (push the host's own
        clock before each :meth:`service`); None goes back to the computer's clock"""
        self._sim.set_clock_us(us)

    @property
    def clock_us(self) -> int:
        """The controller clock, microseconds since 1970 UTC"""
        return self._sim.clock_us

    # ------------------------------------------------------------------------- own memory and test aids

    def value(self, path: str) -> Any:
        """The value of a tag path (``Program:Main.tag[1].member``) in the simulator's own memory (not the host's
        image): a number, bool, string, list or dict"""
        return json.loads(self._sim.value(path))

    def set_value(self, path: str, value: Any) -> None:
        """Sets the value of a tag path in the simulator's own memory (members left out of a dict are unchanged)"""
        self._sim.set_value(path, json.dumps(value))

    def inject(self, fault: Dict[str, Any]) -> None:
        """
        Injects a fault (several can be active), as the simulator binary's ``fault`` command:
        ``{"drop_replies": n}``, ``{"delay_ms": n}``, ``{"refuse_connections": True}``,
        ``{"close_connections": True}``, ``{"tag_status": {"tag", "status", "ext"}}`` or
        ``{"service_status": {"service", "class", "status", "ext"}}``.
        """
        self._sim.inject(json.dumps(fault))

    def clear_faults(self) -> None:
        """Removes every fault"""
        self._sim.clear_faults()

    @property
    def requests(self) -> int:
        """The number of requests (encapsulation frames) received so far"""
        return self._sim.requests

    def record(self, on: bool) -> None:
        """Starts or stops keeping every request frame received"""
        self._sim.record(on)

    def take_received(self) -> list:
        """The request frames received since recording started or the last call, in order"""
        return self._sim.take_received()
