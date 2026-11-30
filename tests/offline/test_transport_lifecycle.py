"""Connection lifecycle regressions; no PLC required."""
from unittest import mock

import pytest

from ciplink import CIPDriver, CommError


@pytest.mark.parametrize("size,extended", [(100, False), (500, False), (511, False), (512, True), (4000, True)])
def test_connection_size_selects_forward_open_format(size, extended):
    driver = CIPDriver("127.0.0.1", connection_size=size)
    assert driver.connection_size == size
    assert driver._cfg["extended forward open"] == extended


@pytest.mark.parametrize("size", [0, -1, 65536, True, 4000.5, "500"])
def test_invalid_connection_size_is_rejected(size):
    with pytest.raises(ValueError):
        CIPDriver("127.0.0.1", connection_size=size)


@pytest.mark.parametrize("timeout", [0, -1, True, "5", float("inf"), float("nan")])
def test_invalid_socket_timeout_is_rejected(timeout):
    with pytest.raises(ValueError):
        CIPDriver("127.0.0.1", socket_timeout=timeout)


def test_context_body_is_not_entered_after_failed_registration():
    driver = CIPDriver("127.0.0.1")
    entered = False
    with mock.patch.object(driver, "open", return_value=False):
        with pytest.raises(CommError):
            with driver:
                entered = True
    assert not entered
