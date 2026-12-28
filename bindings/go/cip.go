package ciplink

/*
#include <stdlib.h>
#include "shim.h"
*/
import "C"

import (
	"encoding/json"
	"fmt"
	"runtime/cgo"
	"time"
	"unsafe"
)

// CIPDriver is a plain EtherNet/IP (CIP) driver: generic messages, raw frames and device browsing, no tag reads.
// LogixDriver and SLCDriver embed it, so its calls work on them too. It has no request queue: Read, Write,
// Subscribe, ConnectionEvents and Stats return StatusUnsupported.
type CIPDriver struct {
	*Driver
}

// NewCIP makes a plain CIP driver for path ("ip", "ip/slot", a CIP route, or "ip:port"). Not connected until
// Open.
func NewCIP(path string, opts CIPOptions) (*CIPDriver, error) {
	d, err := newDriver(path, opts.json(), func(p, o *C.char, out **C.CiplinkDriver) C.enum_CiplinkStatus {
		return C.ciplink_cip_new(p, o, out)
	})
	if err != nil {
		return nil, err
	}
	return &CIPDriver{d}, nil
}

// ConnectionSize is the connection size the next Forward Open uses.
func (d *CIPDriver) ConnectionSize() (int, error) {
	var size C.uint16_t
	err := d.call(func(h *C.CiplinkDriver) C.enum_CiplinkStatus { return C.ciplink_connection_size(h, &size) })
	return int(size), err
}

// SetConnectionSize sets the connection size (1 to 65535; above 511 a Large Forward Open) of the next Forward
// Open. Changing it while the CIP connection is open is a StatusRequest error: Disconnect first.
func (d *CIPDriver) SetConnectionSize(size int) error {
	if size < 1 || size > 65535 {
		return newError(StatusInvalidArgument, fmt.Sprintf("connection size %d is not 1 to 65535", size))
	}
	return d.call(func(h *C.CiplinkDriver) C.enum_CiplinkStatus {
		return C.ciplink_set_connection_size(h, C.uint16_t(size))
	})
}

// Message is a CIP generic message (explicit messaging), like a Logix MSG instruction.
type Message struct {
	Service  uint8  // service code, such as 0x0E (Get Attribute Single)
	Class    uint32 // class code
	Instance uint32 // instance, 0 for the class attributes
	// Attribute is the attribute ID; 0 for none.
	Attribute int
	// Data is the request data.
	Data []byte
	// Connected sends over the CIP connection (a Forward Open first if needed); else unconnected.
	Connected bool
	// UnconnectedSend wraps an unconnected request in an Unconnected Send along Route.
	UnconnectedSend bool
	// Route of the Unconnected Send, such as "bp/2"; "" for the driver's path. NoRoute sends it without one.
	Route   string
	NoRoute bool
	// Name is the result's Tag.Name ("" for "generic").
	Name string
}

// GenericMessage sends a CIP message. The result's Value is the reply data as []byte (nil when the reply had
// none); a failed reply status is the result's Error.
func (d *CIPDriver) GenericMessage(m Message) (Tag, error) {
	var msg C.CiplinkMessage
	msg.service = C.uint8_t(m.Service)
	msg.class_code = C.uint32_t(m.Class)
	msg.instance = C.uint32_t(m.Instance)
	msg.attribute = -1
	if m.Attribute > 0 {
		msg.attribute = C.int32_t(m.Attribute)
	}
	data, n := cBytes(m.Data)
	defer C.free(unsafe.Pointer(data))
	msg.request_data, msg.request_data_len = data, n
	msg.connected = C.bool(m.Connected)
	msg.unconnected_send = C.bool(m.UnconnectedSend)
	route := optString(m.Route)
	if m.NoRoute {
		route = cString("")
	}
	defer free(route)
	msg.route_path = route
	name := optString(m.Name)
	defer free(name)
	msg.name = name
	text, err := d.callJSON(func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus {
		return C.ciplink_generic_message(h, &msg, out)
	})
	if err != nil {
		return Tag{}, err
	}
	return parseTag(text)
}

func (d *CIPDriver) rawSend(msg []byte, connected bool) ([]byte, error) {
	data, n := cBytes(msg)
	defer C.free(unsafe.Pointer(data))
	var reply []byte
	err := d.call(func(h *C.CiplinkDriver) C.enum_CiplinkStatus {
		var out *C.uint8_t
		var outLen C.size_t
		var st C.enum_CiplinkStatus
		if connected {
			st = C.ciplink_send_connected(h, data, n, &out, &outLen)
		} else {
			st = C.ciplink_send_unconnected(h, data, n, &out, &outLen)
		}
		reply = takeBytes(out, outLen)
		return st
	})
	return reply, err
}

// SendConnected sends a raw connected CIP message (service, request path and data) in a SendUnitData over the
// current CIP connection and returns the raw reply frame, encapsulation header included. Open the connection
// first; the reply is not checked.
func (d *CIPDriver) SendConnected(message []byte) ([]byte, error) { return d.rawSend(message, true) }

// SendUnconnected sends a raw unconnected CIP message in a SendRRData and returns the raw reply frame.
func (d *CIPDriver) SendUnconnected(message []byte) ([]byte, error) { return d.rawSend(message, false) }

// jsonCall runs a C call that returns JSON and decodes it into T.
func jsonCall[T any](d *Driver, f func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus) (T, error) {
	text, err := d.callJSON(f)
	if err != nil {
		var zero T
		return zero, err
	}
	return parseJSON[T](text)
}

// GetIdentity reads the identity of the device at route ("" for the device at the driver's address, "bp/3" the
// module in slot 3 of its backplane, "bp/2/enet/192.0.2.10" a device behind the module in slot 2).
func (d *CIPDriver) GetIdentity(route string) (Object, error) {
	r := optString(route)
	defer free(r)
	return jsonCall[Object](d.Driver, func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus {
		return C.ciplink_get_identity(h, r, out)
	})
}

// GetApp reads what the ciplink device at route runs, nil for any other device.
func (d *CIPDriver) GetApp(route string) (Object, error) {
	r := optString(route)
	defer free(r)
	return jsonCall[Object](d.Driver, func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus {
		return C.ciplink_get_app(h, r, out)
	})
}

// GetPorts reads the ports of the device at route (its Port Object, like the networks RSWho shows).
func (d *CIPDriver) GetPorts(route string) ([]Object, error) {
	r := optString(route)
	defer free(r)
	return jsonCall[[]Object](d.Driver, func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus {
		return C.ciplink_get_ports(h, r, out)
	})
}

func nodesJSON(nodes []string) *C.char {
	if nodes == nil {
		return nil
	}
	b, _ := json.Marshal(nodes)
	return cString(string(b))
}

// BrowsePort probes every address on port of the device at route for its identity, from workers connections at
// once (0 for 16). nodes are the addresses to probe, nil for the port's own (its slots, or its subnet's hosts).
// The nodes come back in address order, each {"route", "address", "identity", "error", "app"}.
func (d *CIPDriver) BrowsePort(route string, port int, nodes []string, workers int) ([]Object, error) {
	if workers <= 0 {
		workers = 16
	}
	r, cn := optString(route), nodesJSON(nodes)
	defer free(r)
	defer free(cn)
	return jsonCall[[]Object](d.Driver, func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus {
		return C.ciplink_browse_port(h, r, C.uint16_t(port), cn, C.size_t(workers), out)
	})
}

// ScanPort is BrowsePort calling found with each node as it answers, in any order, until found returns false.
// found runs on the calling goroutine's thread (the library calls back on the thread that called it, never on one
// of its own); a panic in found stops the scan and is raised again by ScanPort. found must not call methods of the
// same driver: ScanPort holds the driver's lock while the scan runs.
func (d *CIPDriver) ScanPort(route string, port int, nodes []string, workers int, found func(node Object) bool) error {
	if workers <= 0 {
		workers = 16
	}
	r, cn := optString(route), nodesJSON(nodes)
	defer free(r)
	defer free(cn)
	scan := &scanState{found: found}
	h := cgo.NewHandle(scan)
	defer h.Delete()
	err := d.call(func(dh *C.CiplinkDriver) C.enum_CiplinkStatus {
		return C.cl_scan_port(dh, r, C.uint16_t(port), cn, C.size_t(workers), C.uintptr_t(h))
	})
	if scan.panicked != nil {
		panic(scan.panicked)
	}
	return err
}

type scanState struct {
	found    func(Object) bool
	panicked any
}

//export goCiplinkScanNode
func goCiplinkScanNode(user C.uintptr_t, node *C.char) (more C.bool) {
	scan := cgo.Handle(user).Value().(*scanState)
	defer func() {
		// a panic must not unwind into the library
		if p := recover(); p != nil {
			scan.panicked, more = p, false
		}
	}()
	o, err := parseJSON[Object](C.GoString(node))
	if err != nil {
		return false
	}
	return C.bool(scan.found(o))
}

// GetModuleInfo reads the identity of the module in slot of the backplane.
func (d *CIPDriver) GetModuleInfo(slot int) (Object, error) {
	return jsonCall[Object](d.Driver, func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus {
		return C.ciplink_get_module_info(h, C.int64_t(slot), out)
	})
}

// ListIdentity identifies the device at path with ListIdentity; nil if it refused.
func ListIdentity(path string) (Object, error) {
	if err := checkABI(); err != nil {
		return nil, err
	}
	p := cString(path)
	defer free(p)
	var out *C.char
	if err := callThread(func() C.enum_CiplinkStatus { return C.ciplink_list_identity(p, &out) }); err != nil {
		return nil, err
	}
	return parseJSON[Object](takeString(out))
}

// Discover broadcasts ListIdentity to broadcast ("" for 255.255.255.255) and returns the devices that answered.
// It takes a few seconds.
func Discover(broadcast string) ([]Object, error) {
	if err := checkABI(); err != nil {
		return nil, err
	}
	b := optString(broadcast)
	defer free(b)
	var out *C.char
	if err := callThread(func() C.enum_CiplinkStatus { return C.ciplink_discover(b, &out) }); err != nil {
		return nil, err
	}
	return parseJSON[[]Object](takeString(out))
}

// LogixDriver is a ControlLogix, CompactLogix or Micro800 driver: tags by name, the tag list, controller info
// and clock, descriptions and trends, plus everything CIPDriver and Driver do.
type LogixDriver struct {
	CIPDriver
}

// NewLogix makes a Logix driver for path ("ip", "ip/slot", a CIP route, or "ip:port"). Not connected until Open.
func NewLogix(path string, opts LogixOptions) (*LogixDriver, error) {
	d, err := newDriver(path, opts.json(), func(p, o *C.char, out **C.CiplinkDriver) C.enum_CiplinkStatus {
		return C.ciplink_logix_new(p, o, out)
	})
	if err != nil {
		return nil, err
	}
	return &LogixDriver{CIPDriver{d}}, nil
}

// Tags are the uploaded tag definitions by tag name.
func (d *LogixDriver) Tags() (Object, error) {
	return jsonCall[Object](d.Driver, func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus { return C.ciplink_tags(h, out) })
}

// TagList uploads the tag list of program ("" for controller tags, "*" for all, else a program name). With cache
// the result replaces the cached definitions (Tags); filter ("" for none) keeps only the tags whose name, without
// "Program:X.", starts with it.
func (d *LogixDriver) TagList(program string, cache bool, filter string) ([]Object, error) {
	p, f := optString(program), optString(filter)
	defer free(p)
	defer free(f)
	return jsonCall[[]Object](d.Driver, func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus {
		return C.ciplink_tag_list(h, p, C.bool(cache), f, out)
	})
}

// TagInfo is the definition of a tag or member.
func (d *LogixDriver) TagInfo(name string) (Object, error) {
	n := cString(name)
	defer free(n)
	return jsonCall[Object](d.Driver, func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus { return C.ciplink_tag_info(h, n, out) })
}

// DataTypes are the structure data types by name.
func (d *LogixDriver) DataTypes() (Object, error) {
	return jsonCall[Object](d.Driver, func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus { return C.ciplink_data_types(h, out) })
}

// Info is the controller info read on Open (identity, keyswitch, name, programs, tasks, modules).
func (d *LogixDriver) Info() (Object, error) {
	return jsonCall[Object](d.Driver, func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus { return C.ciplink_info(h, out) })
}

// tagCall runs a C call whose result is one tag result, and turns a failed tag into an error.
func (d *Driver) tagCall(f func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus) (Tag, error) {
	text, err := d.callJSON(f)
	if err != nil {
		return Tag{}, err
	}
	t, err := parseTag(text)
	if err != nil {
		return t, err
	}
	return t, t.Err()
}

// PLCTime reads the controller clock.
func (d *LogixDriver) PLCTime() (time.Time, error) {
	t, err := d.tagCall(func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus { return C.ciplink_get_plc_time(h, out) })
	if err != nil {
		return time.Time{}, err
	}
	s, _ := t.Value.(Struct)
	us, _ := s.Get("microseconds")
	n, ok := us.(int64)
	if !ok {
		return time.Time{}, newError(StatusData, fmt.Sprintf("unexpected PLC time %v", t.Value))
	}
	return time.UnixMicro(n).UTC(), nil
}

// SetPLCTime sets the controller clock to when, or to this computer's clock for the zero time.
func (d *LogixDriver) SetPLCTime(when time.Time) error {
	us := int64(-1)
	if !when.IsZero() {
		us = when.UnixMicro()
	}
	_, err := d.tagCall(func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus {
		return C.ciplink_set_plc_time(h, C.int64_t(us), out)
	})
	return err
}

// PLCName reads the controller's program name.
func (d *LogixDriver) PLCName() (string, error) {
	return jsonCall[string](d.Driver, func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus { return C.ciplink_get_plc_name(h, out) })
}

// PLCInfo reads the controller identity and keyswitch.
func (d *LogixDriver) PLCInfo() (Object, error) {
	return jsonCall[Object](d.Driver, func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus { return C.ciplink_get_plc_info(h, out) })
}

// CheckTagTable checks the controller's tag table version and reloads the tag list if it changed; true if it
// did.
func (d *LogixDriver) CheckTagTable() (bool, error) {
	var changed C.bool
	err := d.call(func(h *C.CiplinkDriver) C.enum_CiplinkStatus { return C.ciplink_check_tag_table(h, &changed) })
	return bool(changed), err
}

// TagTableVersion is the tag table version the tag list was loaded at (five numbers, the edit counter first), nil
// if unknown.
func (d *LogixDriver) TagTableVersion() ([]int64, error) {
	return jsonCall[[]int64](d.Driver, func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus {
		return C.ciplink_tag_table_version(h, out)
	})
}

// ReadPlanned reads tags like Read, but reads a structure (or a range of an array) once instead of several of its
// members when that is cheaper at the connection's size. together names structures whose requested members must come
// from one reply, whatever it costs; if they cannot, those tags get an error.
func (d *LogixDriver) ReadPlanned(tags []string, together ...string) ([]Tag, error) {
	arr, n, release := cStrings(tags)
	defer release()
	whole, wholeN, releaseWhole := cStrings(together)
	defer releaseWhole()
	text, err := d.callJSON(func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus {
		return C.ciplink_read_planned(h, arr, n, whole, wholeN, out)
	})
	if err != nil {
		return nil, err
	}
	return parseTags(text)
}

// TagDescriptions reads the Descriptions of tags; each Tag's Value is the text. language is the language code
// (0x7F for the project default); encoding "" for utf-8, or "ascii", "latin-1" or "cp1252".
func (d *LogixDriver) TagDescriptions(tags []string, language uint16, encoding string) ([]Tag, error) {
	arr, n, release := cStrings(tags)
	defer release()
	e := optString(encoding)
	defer free(e)
	text, err := d.callJSON(func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus {
		return C.ciplink_get_tag_descriptions(h, arr, n, C.uint16_t(language), e, out)
	})
	if err != nil {
		return nil, err
	}
	return parseTags(text)
}

// AuthenticateMetadata authenticates the connection for metadata reads (descriptions on firmware that needs
// it), for the current connection only. certificate and privateKeyDER (an unencrypted PKCS #1 or PKCS #8 DER RSA
// key) are both nil for the bundled credentials. Credentials that do not parse or match are a StatusRequest
// error; a refused handshake is a *TagError.
func (d *LogixDriver) AuthenticateMetadata(certificate, privateKeyDER []byte) error {
	var cert, key *C.uint8_t
	var certLen, keyLen C.size_t
	if certificate != nil || privateKeyDER != nil {
		// an empty slice is still credentials (that fail to parse), not the bundled ones
		cert, key = cBytesNonNil(certificate), cBytesNonNil(privateKeyDER)
		certLen, keyLen = C.size_t(len(certificate)), C.size_t(len(privateKeyDER))
		defer C.free(unsafe.Pointer(cert))
		defer C.free(unsafe.Pointer(key))
	}
	_, err := d.tagCall(func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus {
		return C.ciplink_authenticate_metadata(h, cert, certLen, key, keyLen, out)
	})
	return err
}

// SLCDriver is an SLC 500 / MicroLogix driver: data table addresses such as "N7:0", "F8:1{4}" or "B3:0/5", plus
// everything CIPDriver and Driver do.
type SLCDriver struct {
	CIPDriver
}

// NewSLC makes an SLC 500 / MicroLogix driver for path. Not connected until Open.
func NewSLC(path string, opts SLCOptions) (*SLCDriver, error) {
	d, err := newDriver(path, opts.json(), func(p, o *C.char, out **C.CiplinkDriver) C.enum_CiplinkStatus {
		return C.ciplink_slc_new(p, o, out)
	})
	if err != nil {
		return nil, err
	}
	return &SLCDriver{CIPDriver{d}}, nil
}

// ProcessorType reads the processor type, such as "1747-L552"; "" if unknown.
func (d *SLCDriver) ProcessorType() (string, error) {
	p, err := jsonCall[*string](d.Driver, func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus {
		return C.ciplink_slc_processor_type(h, out)
	})
	if err != nil || p == nil {
		return "", err
	}
	return *p, nil
}

// DatalogQueue reads count records of data log queue queue (an entry is nil where a record could not be read).
func (d *SLCDriver) DatalogQueue(count int, queue uint8) ([]any, error) {
	return jsonCall[[]any](d.Driver, func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus {
		return C.ciplink_slc_datalog_queue(h, C.size_t(count), C.uint8_t(queue), out)
	})
}

// FileInfo is one data file of SLCDriver.FileDirectory.
type FileInfo struct {
	Elements int `json:"elements"`
	Length   int `json:"length"` // in bytes
}

// FileDirectory reads the data file directory by file name ("N7", "F8", ...).
func (d *SLCDriver) FileDirectory() (map[string]FileInfo, error) {
	return jsonCall[map[string]FileInfo](d.Driver, func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus {
		return C.ciplink_slc_file_directory(h, out)
	})
}
