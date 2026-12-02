"""
The classic S7comm driver for Siemens S7-300 / S7-400 CPUs, and S7-1200 / S7-1500 CPUs with PUT/GET access enabled
(ISO-on-TCP, port 102).  For the symbolic, TLS-secured protocol of the S7-1200 / S7-1500 see
:class:`~ciplink.S7PlusDriver`.
"""

__all__ = [
    "S7Driver",
]

from typing import Any, Dict, List, Optional, Tuple, Union

from . import _core
from .exceptions import CommError
from .subscription import _Session
from .tag import Tag

AtomicValueType = Union[int, float, bool, str]
TagValueType = Union[AtomicValueType, List[AtomicValueType]]
ReadWriteReturnType = Union[Tag, List[Tag]]


class S7Driver(_Session):
    """
    A classic S7comm driver.

    Tag names are absolute addresses: ``DB1.DBX0.0`` (BOOL), ``DB1.DBB4`` (BYTE), ``DB1.DBW2`` (WORD), ``DB1.DBD4``
    (DWORD), the same for ``I`` (``E``), ``Q`` (``A``) and ``M`` (``I0.1``, ``QB4``, ``MW10``), ``T5`` (timer, in
    milliseconds) and ``C3`` (counter).  A ``:TYPE`` suffix reads another type from that byte (``DB1.DBW2:INT``,
    ``DB1.DBD4:REAL``, ``DB2.DBB0:STRING[20]``) and ``{n}`` an array (``DB1.DBD4:REAL{10}``).  On an S7-1200 /
    S7-1500, data blocks need optimized block access turned off.  A result's ``type`` is the S7 type name
    (``"WORD"``, ``"REAL[10]"``).

    ``reconnect``, ``keep_alive``, ``max_queue``, ``request_deadline``, ``hex_dump``, :meth:`stats`,
    :meth:`read_async`, :meth:`write_async`, :meth:`subscribe` and :meth:`on_connection` are those of
    :class:`~ciplink.LogixDriver`.

    :param path: ``host`` or ``host:port`` (port 102 by default)
    :param rack: the CPU's rack (0 to 7)
    :param slot: the CPU's slot: 2 on an S7-300, 1 on an S7-1200 / S7-1500, from the hardware configuration on an
        S7-400
    :param connection_type: 1 PG (programming device), 2 OP (operator panel), 3 S7 basic
    :param local_tsap: the local TSAP
    :param remote_tsap: the remote TSAP instead of the one made of ``connection_type``, ``rack`` and ``slot``
    :param pdu_size: the PDU size to ask for; the CPU answers with what it supports (see :attr:`pdu_size`)
    :param max_items: most items in one request
    :param socket_timeout: seconds to wait for a reply
    :param reconnect: reconnect in the background when the link is lost
    :param keep_alive: seconds of idle time before a keep-alive request (a Read SZL), None for none
    """

    def __init__(self, path: str, *, rack: int = 0, slot: int = 1, connection_type: int = 1,
                 local_tsap: int = 0x0100, remote_tsap: Optional[int] = None, pdu_size: int = 960,
                 max_items: int = 20, socket_timeout: float = 5.0, reconnect: bool = True,
                 keep_alive: Optional[float] = 30.0, max_queue: Optional[int] = None,
                 request_deadline: Optional[float] = None, hex_dump: bool = False):
        self._init_session()
        self._path = path
        self._core = _core.S7Driver(path, rack, slot, connection_type, local_tsap, remote_tsap, pdu_size, max_items,
                                    socket_timeout, bool(reconnect), keep_alive, max_queue, request_deadline,
                                    bool(hex_dump))

    def open(self) -> bool:
        """connects (TCP, COTP to the CPU's TSAP, setup communication); False if the CPU refused the connection"""
        return self._core.open()

    def close(self) -> None:
        """closes the connection: queued requests fail with a CommError, subscriptions end, reconnecting stops"""
        self._close_subscriptions()
        self._core.close()

    def __enter__(self):
        if not self.open():
            raise CommError("the CPU refused the connection: check rack and slot")
        return self

    def __exit__(self, exc_type, exc_val, exc_tb):
        self.close()
        return False

    def __repr__(self):
        return f"{self.__class__.__name__}(path={self._path!r})"

    def __str__(self):
        return str(self._core)

    @property
    def connected(self) -> bool:
        """True while connected"""
        return self._core.connected

    @property
    def pdu_size(self) -> Optional[int]:
        """the PDU size setup communication negotiated, None before the first open"""
        return self._core.pdu_size

    @property
    def socket_timeout(self) -> float:
        """seconds to wait for a reply"""
        return self._core.get_socket_timeout()

    @socket_timeout.setter
    def socket_timeout(self, seconds: float):
        self._core.set_socket_timeout(seconds)

    def read(self, *tags: str) -> ReadWriteReturnType:
        """
        Reads addresses, in as few requests as the PDU size allows.  A tag that fails has its ``error`` set (an item
        return code of the CPU, or a malformed address); a lost link raises CommError.

        :return: a ``Tag``, or a list of them for several tags
        """
        if not tags:
            return []
        results = self._core.read(list(tags))
        return results if len(tags) > 1 else results[0]

    def write(self, *tags_values: Union[str, TagValueType, Tuple[str, TagValueType]]) -> ReadWriteReturnType:
        """
        Writes addresses: ``write('MW10', 5)`` or ``write(('MW10', 5), ('DB1.DBX0.0', True))``.  An array takes a
        list; a BOOL array is written bit by bit and a value longer than one request in pieces (not atomic).

        :return: a ``Tag``, or a list of them for several pairs
        """
        if not tags_values:
            return []
        if len(tags_values) == 2 and isinstance(tags_values[0], str):
            tags_values = ((*tags_values,),)
        results = self._core.write(tags_values)
        return results if len(results) > 1 else results[0]

    async def read_async(self, *tags: str) -> ReadWriteReturnType:
        """:meth:`read` for asyncio: same arguments and results; reads queued together go out as one request list"""
        if not tags:
            return []
        results = await self._await_core(self._core.read_async, list(tags))
        return results if len(tags) > 1 else results[0]

    async def write_async(self, *tags_values: Union[str, TagValueType, Tuple[str, TagValueType]]
                          ) -> ReadWriteReturnType:
        """:meth:`write` for asyncio: same arguments and results; writes run in the order they were made"""
        if not tags_values:
            return []
        if len(tags_values) == 2 and isinstance(tags_values[0], str):
            tags_values = ((*tags_values,),)
        results = await self._await_core(self._core.write_async, tags_values)
        return results if len(results) > 1 else results[0]

    def get_plc_info(self) -> Dict[str, Any]:
        """
        The CPU identity read from its system status lists: ``order_number``, ``firmware``, ``module_type``,
        ``module_name``, ``station_name``, ``serial_number`` (None where the CPU gives none) and ``pdu_size``
        """
        return self._core.get_plc_info()
