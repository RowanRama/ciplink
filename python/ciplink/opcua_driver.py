"""
An OPC UA client: read, write, browse and subscribe on any OPC UA server (PLCs, gateways, SCADA) over ``opc.tcp``.
"""

__all__ = [
    "OpcUaDriver",
]

from typing import Any, Dict, List, Optional, Tuple, Union

from . import _core
from .subscription import _Session
from .tag import Tag

AtomicValueType = Union[int, float, bool, str, bytes]
TagValueType = Union[AtomicValueType, List[AtomicValueType]]
ReadWriteReturnType = Union[Tag, List[Tag]]


class OpcUaDriver(_Session):
    """
    A client for an OPC UA server.

    Tags are NodeId strings: ``ns=2;s=Line1.Speed``, ``i=2258``, ``ns=1;g=<guid>``, ``ns=1;b=<base64>``, or with the
    namespace URI instead of its index, ``nsu=urn:example;s=Line1.Speed``.  Values map to Python: Boolean is
    ``bool``; the integer types ``int``; Float and Double ``float``; String, LocalizedText, QualifiedName, Guid and
    NodeId ``str``; DateTime an RFC 3339 UTC ``str``; ByteString ``bytes``; arrays ``list``.  A result's ``type`` is
    the OPC UA built-in type name (``"Double"``, ``"Int32[3]"``).  A write converts the value to the node's type.

    :meth:`subscribe` makes an OPC UA subscription with a monitored item per node: the server reports changes.
    After a lost connection the driver reconnects by itself, reactivating the session (or making a new one and
    moving the subscriptions over).

    ``reconnect``, ``keep_alive``, ``max_queue``, ``request_deadline``, ``hex_dump``, :meth:`stats`,
    :meth:`read_async`, :meth:`write_async`, :meth:`subscribe` and :meth:`on_connection` are those of
    :class:`~ciplink.LogixDriver`; ``hex_dump`` has no effect (the library does not expose its frames) and the
    byte counts of :meth:`stats` stay 0.

    :param url: ``opc.tcp://host:port/path`` (port 4840 by default)
    :param security_policy: ``"None"``, ``"Basic256Sha256"``, ``"Aes128_Sha256_RsaOaep"`` or ``"Aes256_Sha256_RsaPss"``
    :param security_mode: ``"None"``, ``"Sign"`` or ``"SignAndEncrypt"``
    :param username: a username identity (anonymous if None)
    :param password: its password
    :param certificate_path: the client certificate (DER or PEM), absolute or relative to ``pki_dir``; None makes a
                             self-signed one there on first use (when the policy is not None)
    :param private_key_path: its private key (PEM); set both or neither
    :param pki_dir: the PKI directory (own certificate, ``trusted/`` and ``rejected/`` server certificates); None is
                    per user: ``ciplink/opcua-pki`` in ``%LOCALAPPDATA%`` on Windows, else in ``$XDG_DATA_HOME``
                    (or ``~/.local/share``)
    :param trust_server_certs: development only: accept any server certificate unchecked; by default it must be in
                               ``pki_dir/trusted`` and valid (an unknown one is refused and kept in
                               ``pki_dir/rejected``: move it to ``trusted/`` to trust it)
    :param timeout: seconds to wait for each request
    :param reconnect: reconnect in the background when the link is lost
    :param keep_alive: seconds of idle time before a keep-alive read, None for none
    """

    def __init__(self, url: str, *, security_policy: str = "None", security_mode: str = "None",
                 username: Optional[str] = None, password: Optional[str] = None,
                 certificate_path: Optional[str] = None, private_key_path: Optional[str] = None,
                 pki_dir: Optional[str] = None, trust_server_certs: bool = False, timeout: float = 10.0,
                 reconnect: bool = True, keep_alive: Optional[float] = 30.0, max_queue: Optional[int] = None,
                 request_deadline: Optional[float] = None, hex_dump: bool = False):
        self._init_session()
        self._url = url
        self._core = _core.OpcUaDriver(url, security_policy, security_mode, username, password, certificate_path,
                                       private_key_path, pki_dir, bool(trust_server_certs), float(timeout),
                                       bool(reconnect), keep_alive, max_queue, request_deadline, bool(hex_dump))

    def open(self) -> bool:
        """connects and activates a session; a refused connection, certificate or identity raises CommError"""
        return self._core.open()

    def close(self) -> None:
        """closes the session: queued requests fail with a CommError, subscriptions end, reconnecting stops"""
        self._close_subscriptions()
        self._core.close()

    def __enter__(self):
        self.open()
        return self

    def __exit__(self, exc_type, exc_val, exc_tb):
        self.close()
        return False

    def __repr__(self):
        return f"{self.__class__.__name__}(url={self._url!r})"

    def __str__(self):
        return str(self._core)

    @property
    def connected(self) -> bool:
        """True while the session is connected"""
        return self._core.connected

    @property
    def url(self) -> str:
        """the endpoint URL, with the default port filled in"""
        return self._core.url

    # ---- reads and writes

    def read(self, *tags: str) -> ReadWriteReturnType:
        """
        Reads the value of nodes in one Read request.  A node that fails has its ``error`` set.

        :param tags: one or many NodeId strings
        :return: a single or list of ``Tag`` objects
        """
        if not tags:
            return []
        results = self._core.read(list(tags))
        return results if len(tags) > 1 else results[0]

    def write(self, *tags_values: Union[str, TagValueType, Tuple[str, TagValueType]]) -> ReadWriteReturnType:
        """
        Writes the value of nodes in one Write request, each converted to the node's type.

        :param tags_values: a NodeId and value as two arguments, ``write('ns=2;s=x', value)``, or one or more
                            (NodeId, value) tuples, ``write(('ns=2;s=a', 1), ('ns=2;s=b', 2))``
        :return: a single or list of ``Tag`` objects
        """
        if not tags_values:
            return []
        if len(tags_values) == 2 and isinstance(tags_values[0], str):
            tags_values = ((*tags_values,),)
        results = self._core.write(tags_values)
        return results if len(results) > 1 else results[0]

    async def read_async(self, *tags: str) -> ReadWriteReturnType:
        """:meth:`read` for asyncio: same arguments and results; reads queued together go out as one request"""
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

    # ---- the address space

    def browse(self, node: str = "i=85") -> List[Dict[str, Any]]:
        """
        The children of ``node`` (``"i=85"``, the Objects folder, to start): a list of dicts of ``node_id``,
        ``browse_name``, ``display_name``, ``node_class`` (``"Object"``, ``"Variable"``, ...) and ``data_type`` (a
        variable's type name, such as ``"Double"`` or ``"Int16[]"``, else None).
        """
        return self._core.browse(node)
