"""Tests for the transport fixes (timeouts, sequence counter)."""
import sys
import threading

from ciplink import CIPDriver
from ciplink.const import PRIORITY, TIMEOUT_TICKS
from ciplink.packets import SendUnitDataRequestPacket


def test_unconnected_send_timeout_is_below_socket_timeout():
    # router timeout = 2^(priority/time_tick low nibble) ms * ticks
    router_timeout_ms = (2 ** (PRIORITY[0] & 0x0F)) * TIMEOUT_TICKS[0]
    assert router_timeout_ms < CIPDriver("1.2.3.4").socket_timeout * 1000


def test_threads_share_the_sequence_counter():
    # a generator raises 'generator already executing' when two threads call next() at once
    driver = CIPDriver("1.2.3.4")
    errors = []

    def build():
        try:
            for _ in range(20000):
                SendUnitDataRequestPacket(driver._sequence)
        except ValueError as err:
            errors.append(err)

    interval = sys.getswitchinterval()
    sys.setswitchinterval(1e-6)
    try:
        threads = [threading.Thread(target=build) for _ in range(4)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
    finally:
        sys.setswitchinterval(interval)

    assert not errors
    # 80000 numbers taken, counting 1..65535 and wrapping back to 1
    assert SendUnitDataRequestPacket(driver._sequence)._sequence == 80000 - 65535 + 1
