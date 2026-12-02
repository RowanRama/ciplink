"""Every public import path the docs and examples use still imports, and the helpers the Rust core serves."""

import importlib

import pytest

# module -> names imported from it in docs/, examples/ or the API reference (docs/api-python.md, cip-reference.md)
PUBLIC = {
    "ciplink": [
        "LogixDriver", "SLCDriver", "CIPDriver", "ModbusDriver", "S7PlusDriver", "S7Driver", "OpcUaDriver", "Subscription",
        "ConnectionEvent",
        "Tag", "ErrorKind", "TagError", "Trend", "TrendSample", "TrendPen", "LogixMetadataCredentials", "Adapter",
        "PycommError", "CommError", "DataError", "BufferEmptyError", "ResponseError", "RequestError",
        "Services", "ClassCode", "DataTypes", "Struct", "Array", "DINT", "INT", "USINT", "UINT", "REAL", "STRING",
        "SHORT_STRING", "PADDED_EPATH", "PortSegment", "parse_connection_path", "with_forward_open",
        "configure_default_logger", "LOG_VERBOSE", "__version__", "__version_info__",
        "STATUS", "SERVICE_STATUS", "EXTEND_CODES", "VENDORS", "PRODUCT_TYPES", "STATES", "KEYSWITCH",
        "EXTERNAL_ACCESS", "PCCC_ERROR_CODE", "FileObjectServices", "FileObjectInstances",
        "FileObjectInstanceAttributes", "UDINT", "n_bytes",
    ],
    "ciplink.adapter": ["Adapter"],
    "ciplink.server": ["TagServer"],
    "ciplink.logger": ["configure_default_logger", "LOG_VERBOSE"],
    "ciplink.exceptions": ["PycommError", "CommError", "DataError", "BufferEmptyError", "ResponseError",
                           "RequestError"],
    "ciplink.tag": ["Tag", "ErrorKind", "TagError"],
    "ciplink.const": ["MSG_ROUTER_PATH", "HEADER_SIZE", "PRIORITY", "TIMEOUT_TICKS", "SUCCESS"],
    "ciplink.map": ["EnumMap"],
    "ciplink.util": ["cycle", "strip_array", "get_array_index"],
    "ciplink.cip": ["ClassCode", "DataTypes", "Services", "UINT", "ConnectionManagerServices", "PADDED_EPATH",
                    "SERVICE_STATUS", "EXTEND_CODES", "VENDORS", "PRODUCT_TYPES"],
    "ciplink.cip.data_types": ["DataType", "Struct", "Array", "DINT", "STRING"],
    "ciplink.cip.services": ["EncapsulationCommands", "Services", "ConnectionManagerServices",
                             "FileObjectServices"],
    "ciplink.cip.object_library": ["ClassCode", "CommonClassAttributes", "IdentityObjectInstanceAttributes",
                                   "ConnectionManagerInstances", "FileObjectClassAttributes",
                                   "FileObjectInstanceAttributes", "FileObjectInstances"],
    "ciplink.cip.status_info": ["EXTERNAL_ACCESS", "STATES", "KEYSWITCH", "STATUS", "SERVICE_STATUS",
                                "EXTEND_CODES", "PCCC_ERROR_CODE", "PRODUCT_TYPES", "VENDORS"],
    "ciplink.cip.pccc": ["PCCC_STRING", "PCCC_ASCII"],
    "ciplink.custom_types": ["ModuleIdentityObject", "ListIdentityObject", "FixedSizeString", "StructTag"],
    "ciplink.packets": ["RequestPacket", "ResponsePacket", "SendUnitDataRequestPacket", "SendRRDataRequestPacket",
                        "GenericConnectedRequestPacket", "GenericUnconnectedRequestPacket"],
    "ciplink.packets.util": ["get_service_status", "get_extended_status", "get_extended_status_code",
                             "status_kind", "request_path", "tag_request_path"],
    "ciplink.logix_auth": ["LogixMetadataCredentials", "validate_metadata_certificate"],
    "ciplink.logix_metadata": ["build_description_request", "decode_description_response"],
    "ciplink.cip_driver": ["CIPDriver"],
    "ciplink.logix_driver": ["LogixDriver"],
    "ciplink.slc_driver": ["SLCDriver"],
    "ciplink.modbus_driver": ["ModbusDriver"],
    "ciplink.s7plus_driver": ["S7PlusDriver"],
    "ciplink.s7_driver": ["S7Driver"],
    "ciplink.opcua_driver": ["OpcUaDriver"],
}


@pytest.mark.parametrize("module", sorted(PUBLIC))
def test_public_import_paths(module):
    imported = importlib.import_module(module)
    missing = [name for name in PUBLIC[module] if not hasattr(imported, name)]
    assert not missing, f"{module} lacks {missing}"


def test_status_tables_come_from_the_core():
    from ciplink import EXTEND_CODES, KEYSWITCH, PRODUCT_TYPES, SERVICE_STATUS, STATES, STATUS, VENDORS

    assert SERVICE_STATUS[0x04].startswith("IOI syntax error")
    assert EXTEND_CODES[0x01][0x0100] == "Connection in use"
    assert KEYSWITCH[96][16] == "RUN" and STATUS[0x65].startswith("The target received")
    assert STATES[200] == "Reserved" and STATES[255] == "Default for Get_Attributes_All service"
    assert VENDORS[1] == "Rockwell Automation/Allen-Bradley" and VENDORS["Rockwell Automation/Allen-Bradley"] == 1
    assert PRODUCT_TYPES[0x0E] == "Programmable Logic Controller"
    assert PRODUCT_TYPES["Programmable Logic Controller"] == 0x0E


def test_status_helpers():
    from ciplink import ErrorKind
    from ciplink.packets.util import get_extended_status, get_extended_status_code, get_service_status, status_kind

    assert get_service_status(0x0F) == "Permission denied"
    assert get_service_status(0xAB) == "Unknown Error (ab)"
    reply = bytes([0x01, 0x01, 0x00, 0x01])  # Connection failure, one word of extended status: 0x0100
    assert get_extended_status(reply, 0) == "Connection in use  (01, 100)"
    assert get_extended_status_code(reply, 0) == 0x0100
    assert get_extended_status(b"\x04\x00", 0) is None and get_extended_status_code(b"\x04\x00", 0) is None
    assert status_kind(0x05) is ErrorKind.NOT_FOUND and status_kind(0xFF, 0x2107) is ErrorKind.BAD_VALUE
    assert status_kind(0xFF) is ErrorKind.DEVICE
    # any byte buffer and out-of-range codes, as the reference driver took them
    text = "Connection in use  (01, 100)"
    assert get_extended_status(bytearray(reply), 0) == get_extended_status(memoryview(reply), 0) == text
    assert get_extended_status_code(bytearray(bytes(1) + reply), 1) == 0x0100
    assert get_extended_status_code(reply, -1) is None and get_extended_status_code(None, 0) is None
    assert get_service_status(0x100) == "Unknown Error (100)"
    assert status_kind(0x100) is ErrorKind.DEVICE and status_kind(0xFF, 0x10000) is ErrorKind.DEVICE


def test_bundled_metadata_credentials_load_from_the_core():
    from ciplink import LogixMetadataCredentials

    credentials = LogixMetadataCredentials.bundled()
    assert len(credentials.certificate) in (281, 285)
