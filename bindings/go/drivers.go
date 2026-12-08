package ciplink

/*
#include <stdlib.h>
#include "ciplink.h"
*/
import "C"

import "unsafe"

// ModbusDriver is a Modbus TCP or RTU driver. Tags are the names of its map file or plain addresses such as
// "hr100:float32" (0-based protocol addresses: holding register 40001 is "hr0").
type ModbusDriver struct {
	*Driver
}

// NewModbus makes a Modbus driver for path: "tcp://host[:port][?unit=N]" (Modbus TCP), "rtu://PORT[?baud=..&
// parity=..&data=..&stop=..&unit=N]" (RTU on a serial port) or "rtu+tcp://host[:port][?unit=N]" (RTU frames over
// TCP, for serial gateways). Not connected until Open.
func NewModbus(path string, opts ModbusOptions) (*ModbusDriver, error) {
	d, err := newDriver(path, opts.json(), func(p, o *C.char, out **C.CiplinkDriver) C.enum_CiplinkStatus {
		return C.ciplink_modbus_new(p, o, out)
	})
	if err != nil {
		return nil, err
	}
	return &ModbusDriver{d}, nil
}

// ModbusDeviceInfo is the device identification of ModbusDriver.DeviceInfo ("" for an object the device lacks).
type ModbusDeviceInfo struct {
	VendorName          string `json:"vendor_name"`
	ProductCode         string `json:"product_code"`
	Revision            string `json:"revision"`
	VendorURL           string `json:"vendor_url"`
	ProductName         string `json:"product_name"`
	ModelName           string `json:"model_name"`
	UserApplicationName string `json:"user_application_name"`
}

// DeviceInfo reads the device identification (FC43 / MEI 14) of unit (-1 for the path's unit). A device without
// it answers with an exception: StatusResponse.
func (d *ModbusDriver) DeviceInfo(unit int) (ModbusDeviceInfo, error) {
	return jsonCall[ModbusDeviceInfo](d.Driver, func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus {
		return C.ciplink_modbus_device_info(h, C.int32_t(unit), out)
	})
}

// ModbusTag is one row of the map file (ModbusDriver.Tags).
type ModbusTag struct {
	Name        string   `json:"name"`
	Area        string   `json:"area"` // "coil", "discrete", "holding" or "input"
	Address     int      `json:"address"`
	Bit         *int     `json:"bit"`
	Type        string   `json:"type"`     // the map type, such as "float32"
	CIPType     string   `json:"cip_type"` // the type name reads report, such as "REAL"
	Count       int      `json:"count"`
	Order       *string  `json:"order"`
	Unit        *int     `json:"unit"`
	Scale       *float64 `json:"scale"`
	Offset      *float64 `json:"offset"`
	Units       string   `json:"units"`
	Description string   `json:"description"`
	Writable    bool     `json:"writable"`
}

// Tags are the map file's tags in file order (none without a map). No I/O.
func (d *ModbusDriver) Tags() ([]ModbusTag, error) {
	return jsonCall[[]ModbusTag](d.Driver, func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus {
		return C.ciplink_modbus_tags(h, out)
	})
}

// SendPDU sends one raw PDU (function code and data) to unit (-1 for the path's unit) and returns the reply PDU.
// An exception reply is StatusResponse. For functions the driver does not wrap (FC23, file records, ...).
func (d *ModbusDriver) SendPDU(unit int, pdu []byte) ([]byte, error) {
	data, n := cBytes(pdu)
	defer C.free(unsafe.Pointer(data))
	var reply []byte
	err := d.call(func(h *C.CiplinkDriver) C.enum_CiplinkStatus {
		var out *C.uint8_t
		var outLen C.size_t
		st := C.ciplink_modbus_send_pdu(h, C.int32_t(unit), data, n, &out, &outLen)
		reply = takeBytes(out, outLen)
		return st
	})
	return reply, err
}

// S7Driver is a classic S7comm driver (ISO-on-TCP) for an S7-300 / S7-400, or an S7-1200 / S7-1500 with PUT/GET
// access. Tags are absolute addresses: "DB1.DBX0.0", "DB1.DBW2:INT", "DB1.DBD4:REAL{10}", "MW10", "I0.1",
// "DB2.DBB0:STRING[20]", "T5", "C3".
type S7Driver struct {
	*Driver
}

// NewS7 makes a classic S7 driver for path ("host" or "host:port", default port 102). Not connected until Open;
// a CPU refusing the connection (a wrong rack or slot) is a StatusComm error there.
func NewS7(path string, opts S7Options) (*S7Driver, error) {
	d, err := newDriver(path, opts.json(), func(p, o *C.char, out **C.CiplinkDriver) C.enum_CiplinkStatus {
		return C.ciplink_s7_new(p, o, out)
	})
	if err != nil {
		return nil, err
	}
	return &S7Driver{d}, nil
}

// CPUInfo is the identity of a Siemens CPU (S7Driver.PLCInfo): each string "" when the CPU did not say.
type CPUInfo struct {
	OrderNumber  string `json:"order_number"`
	Firmware     string `json:"firmware"`
	ModuleType   string `json:"module_type"`
	ModuleName   string `json:"module_name"`
	StationName  string `json:"station_name"`
	SerialNumber string `json:"serial_number"`
	PDUSize      int    `json:"pdu_size"`
}

// PLCInfo reads the CPU identity.
func (d *S7Driver) PLCInfo() (CPUInfo, error) {
	return jsonCall[CPUInfo](d.Driver, func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus {
		return C.ciplink_get_plc_info(h, out)
	})
}

// PDUSize is the PDU size setup communication negotiated, 0 before the first Open. No I/O.
func (d *S7Driver) PDUSize() (int, error) {
	var size C.uint16_t
	err := d.call(func(h *C.CiplinkDriver) C.enum_CiplinkStatus { return C.ciplink_s7_pdu_size(h, &size) })
	return int(size), err
}

// S7PlusDriver is an S7comm-plus driver for an S7-1500 / S7-1200 with secure PG/HMI communication (TLS, S7-1500
// firmware 2.9 and later, S7-1200 4.5 and later). Tags are TIA names: "Line1.Conveyor.Speed", "Line1.Items[3]", PLC
// tags by their bare name.
type S7PlusDriver struct {
	*Driver
}

// NewS7Plus makes an S7comm-plus driver for path ("host" or "host:port", default port 102). Not connected until
// Open. A malformed TLSFingerprint is a StatusRequest error.
func NewS7Plus(path string, opts S7PlusOptions) (*S7PlusDriver, error) {
	d, err := newDriver(path, opts.json(), func(p, o *C.char, out **C.CiplinkDriver) C.enum_CiplinkStatus {
		return C.ciplink_s7plus_new(p, o, out)
	})
	if err != nil {
		return nil, err
	}
	return &S7PlusDriver{d}, nil
}

// Tags are the top-level tags (data blocks and PLC tags) by name.
func (d *S7PlusDriver) Tags() (Object, error) {
	return jsonCall[Object](d.Driver, func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus { return C.ciplink_tags(h, out) })
}

// DataTypes are the structure types by name.
func (d *S7PlusDriver) DataTypes() (Object, error) {
	return jsonCall[Object](d.Driver, func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus { return C.ciplink_data_types(h, out) })
}

// TagList is the flat symbol list: every readable leaf, with "name", "type" and more. Its numbers are int64 (an
// offset, a 32-bit CRC), not float64.
func (d *S7PlusDriver) TagList() ([]Object, error) {
	text, err := d.callJSON(func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus {
		return C.ciplink_tag_list(h, nil, false, nil, out)
	})
	if err != nil {
		return nil, err
	}
	return parseIntegers[[]Object](text)
}

// TagInfo is the definition of a tag or member, numbers as in TagList; an unknown name is a StatusRequest error.
func (d *S7PlusDriver) TagInfo(name string) (Object, error) {
	n := cString(name)
	defer free(n)
	text, err := d.callJSON(func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus { return C.ciplink_tag_info(h, n, out) })
	if err != nil {
		return nil, err
	}
	return parseIntegers[Object](text)
}

// PLCName reads the CPU's name.
func (d *S7PlusDriver) PLCName() (string, error) {
	return jsonCall[string](d.Driver, func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus { return C.ciplink_get_plc_name(h, out) })
}

// PLCInfo reads the CPU information.
func (d *S7PlusDriver) PLCInfo() (Object, error) {
	return jsonCall[Object](d.Driver, func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus { return C.ciplink_get_plc_info(h, out) })
}

// Info is the CPU information plus the certificate "fingerprint".
func (d *S7PlusDriver) Info() (Object, error) {
	return jsonCall[Object](d.Driver, func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus { return C.ciplink_info(h, out) })
}

// Fingerprint is the SHA-256 fingerprint ("AB:CD:...") of the certificate the PLC presented at the latest TLS
// handshake, "" before one. A handshake refused by S7PlusOptions.TLSFingerprint still sets it.
func (d *S7PlusDriver) Fingerprint() (string, error) {
	p, err := jsonCall[*string](d.Driver, func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus {
		return C.ciplink_s7plus_fingerprint(h, out)
	})
	if err != nil || p == nil {
		return "", err
	}
	return *p, nil
}

// RefreshTags browses the symbol table again; true if the tags or types changed.
func (d *S7PlusDriver) RefreshTags() (bool, error) {
	var changed C.bool
	err := d.call(func(h *C.CiplinkDriver) C.enum_CiplinkStatus { return C.ciplink_s7plus_refresh_tags(h, &changed) })
	return bool(changed), err
}

// TagsVersion is the symbol table's version: the number of browses whose result differed (0 before the first).
// No I/O.
func (d *S7PlusDriver) TagsVersion() (uint64, error) {
	var v C.uint64_t
	err := d.call(func(h *C.CiplinkDriver) C.enum_CiplinkStatus { return C.ciplink_s7plus_tags_version(h, &v) })
	return uint64(v), err
}

// OPCUADriver is an OPC UA client. Tags are NodeId strings: "ns=2;s=Line1.Speed", "i=2258",
// "nsu=urn:example;s=Line1.Speed"; a result's Type is the OPC UA built-in type name ("Double", "Int32[3]").
type OPCUADriver struct {
	*Driver
}

// NewOPCUA makes an OPC UA client for the endpoint url ("opc.tcp://host:port/path", default port 4840). Not
// connected until Open; a refused connection, certificate or identity is a StatusComm error there.
func NewOPCUA(url string, opts OPCUAOptions) (*OPCUADriver, error) {
	d, err := newDriver(url, opts.json(), func(p, o *C.char, out **C.CiplinkDriver) C.enum_CiplinkStatus {
		return C.ciplink_opcua_new(p, o, out)
	})
	if err != nil {
		return nil, err
	}
	return &OPCUADriver{d}, nil
}

// BrowseNode is one child of OPCUADriver.Browse.
type BrowseNode struct {
	NodeID      string `json:"node_id"`
	BrowseName  string `json:"browse_name"`
	DisplayName string `json:"display_name"`
	NodeClass   string `json:"node_class"`
	DataType    string `json:"data_type"` // a variable's type name, else ""
}

// Browse lists the children of node ("" for i=85, the Objects folder).
func (d *OPCUADriver) Browse(node string) ([]BrowseNode, error) {
	if node == "" {
		node = "i=85"
	}
	n := cString(node)
	defer free(n)
	return jsonCall[[]BrowseNode](d.Driver, func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus {
		return C.ciplink_opcua_browse(h, n, out)
	})
}
