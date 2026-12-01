package ciplink

/*
#include <stdlib.h>
#include "ciplink.h"
*/
import "C"

import (
	"encoding/hex"
	"encoding/json"
	"strconv"
	"sync"
	"time"
	"unsafe"
)

// AdapterConfig describes an adapter (StartAdapter). The zero value of a field keeps its default.
type AdapterConfig struct {
	// Inputs, Outputs and Configs are the assemblies: instance number to size in bytes.
	Inputs, Outputs, Configs map[uint32]int
	// Identity of the device; zero fields keep the defaults (device type 0x2B, product code 1, revision 1.1,
	// product name "ciplink adapter").
	VendorID, DeviceType, ProductCode uint16
	RevisionMajor, RevisionMinor      uint8
	Serial                            uint32
	ProductName                       string
	// AppName and AppVersion are what device browsers show of the application.
	AppName, AppVersion string
	// EDS is the EDS file's content, EDSFile its path (not both); EDSName its file name.
	EDS              []byte
	EDSFile, EDSName string
	// Bind is the local IPv4 address (default "0.0.0.0").
	Bind string
	// Port (44818) and IOPort (2222); AnyPort picks a free one.
	Port, IOPort int
	// RPIMin and RPIMax bound the accepted packet intervals (default 2 ms and 3.2 s).
	RPIMin, RPIMax time.Duration
	// InputOnlyHeartbeat (238) and ListenOnlyHeartbeat (237) are the heartbeat assembly instances.
	InputOnlyHeartbeat, ListenOnlyHeartbeat uint32
	// MaxSessions is the most TCP sessions at once (default 64; NoSessions for none).
	MaxSessions int
	// IdleTimeout closes a TCP session silent this long (default 120 s; Forever for never).
	IdleTimeout time.Duration
}

// AnyPort, as AdapterConfig.Port or IOPort, binds a free port.
const AnyPort = -1

// NoSessions, as AdapterConfig.MaxSessions, accepts no TCP session.
const NoSessions = -1

func (c AdapterConfig) json() string {
	o := options{}
	sizes := func(m map[uint32]int) map[string]int {
		s := map[string]int{}
		for k, v := range m {
			s[strconv.FormatUint(uint64(k), 10)] = v
		}
		return s
	}
	o["inputs"], o["outputs"], o["configs"] = sizes(c.Inputs), sizes(c.Outputs), sizes(c.Configs)
	id := map[string]any{}
	if c.VendorID != 0 {
		id["vendor_id"] = c.VendorID
	}
	if c.DeviceType != 0 {
		id["device_type"] = c.DeviceType
	}
	if c.ProductCode != 0 {
		id["product_code"] = c.ProductCode
	}
	if c.RevisionMajor != 0 || c.RevisionMinor != 0 {
		id["revision"] = []int{int(c.RevisionMajor), int(c.RevisionMinor)}
	}
	if c.Serial != 0 {
		id["serial"] = c.Serial
	}
	if c.ProductName != "" {
		id["product_name"] = c.ProductName
	}
	o["identity"] = id
	for k, v := range map[string]string{"app_name": c.AppName, "app_version": c.AppVersion, "eds_file": c.EDSFile,
		"eds_name": c.EDSName, "bind": c.Bind} {
		if v != "" {
			o[k] = v
		}
	}
	if c.EDS != nil {
		o["eds"] = map[string]string{"$bytes": hex.EncodeToString(c.EDS)}
	}
	for k, v := range map[string]int{"port": c.Port, "io_port": c.IOPort, "max_sessions": c.MaxSessions} {
		switch {
		case v < 0:
			o[k] = 0
		case v > 0:
			o[k] = v
		}
	}
	o.seconds("rpi_min", c.RPIMin)
	o.seconds("rpi_max", c.RPIMax)
	o.seconds("idle_timeout", c.IdleTimeout)
	if c.InputOnlyHeartbeat != 0 {
		o["input_only_heartbeat"] = c.InputOnlyHeartbeat
	}
	if c.ListenOnlyHeartbeat != 0 {
		o["listen_only_heartbeat"] = c.ListenOnlyHeartbeat
	}
	return o.json()
}

// Adapter is ciplink as an EtherNet/IP I/O device that a Logix controller finds in RSWho and owns in its I/O
// tree. The I/O runs on the library's threads, so a slow application never makes a packet late. Safe for
// concurrent use: one goroutine can wait in NextEvent while others set inputs.
type Adapter struct {
	mu sync.RWMutex // read-held by every call; Close takes it to free the handle
	h  *C.CiplinkAdapter
	// Address is "ip:port" of explicit messages and ListIdentity; IOAddress "ip:port" of class 1 I/O.
	Address, IOAddress string
}

// StartAdapter starts an adapter: binds its ports and starts its I/O threads. A config the adapter refuses is a
// StatusRequest error, a port that is taken a StatusComm error.
func StartAdapter(config AdapterConfig) (*Adapter, error) {
	if err := checkABI(); err != nil {
		return nil, err
	}
	cc := cString(config.json())
	defer free(cc)
	a := &Adapter{}
	if err := callThread(func() C.enum_CiplinkStatus { return C.ciplink_adapter_start(cc, &a.h) }); err != nil {
		return nil, err
	}
	addr, err := adapterJSON[struct {
		Address   string `json:"address"`
		IOAddress string `json:"io_address"`
	}](a, func(h *C.CiplinkAdapter, out **C.char) C.enum_CiplinkStatus { return C.ciplink_adapter_addresses(h, out) })
	if err != nil {
		_ = a.Close()
		return nil, err
	}
	a.Address, a.IOAddress = addr.Address, addr.IOAddress
	return a, nil
}

var errAdapterClosed = newError(StatusInvalidArgument, "ciplink: adapter is closed")

func (a *Adapter) call(f func(h *C.CiplinkAdapter) C.enum_CiplinkStatus) error {
	a.mu.RLock()
	defer a.mu.RUnlock()
	if a.h == nil {
		return errAdapterClosed
	}
	return callThread(func() C.enum_CiplinkStatus { return f(a.h) })
}

func adapterJSON[T any](a *Adapter, f func(h *C.CiplinkAdapter, out **C.char) C.enum_CiplinkStatus) (T, error) {
	var text string
	err := a.call(func(h *C.CiplinkAdapter) C.enum_CiplinkStatus {
		var out *C.char
		st := f(h, &out)
		text = takeString(out)
		return st
	})
	if err != nil {
		var zero T
		return zero, err
	}
	return parseJSON[T](text)
}

func (a *Adapter) bytes(f func(h *C.CiplinkAdapter, out **C.uint8_t, n *C.size_t) C.enum_CiplinkStatus) ([]byte, error) {
	var b []byte
	err := a.call(func(h *C.CiplinkAdapter) C.enum_CiplinkStatus {
		var out *C.uint8_t
		var n C.size_t
		st := f(h, &out, &n)
		b = takeBytes(out, n)
		return st
	})
	return b, err
}

// SetInput sets an input assembly's data, sent in the next T->O packets; shorter data leaves the rest zero.
func (a *Adapter) SetInput(instance uint32, data []byte) error {
	p, n := cBytes(data)
	defer C.free(unsafe.Pointer(p))
	return a.call(func(h *C.CiplinkAdapter) C.enum_CiplinkStatus {
		return C.ciplink_adapter_set_input(h, C.uint32_t(instance), p, n)
	})
}

// Input is an input assembly's current data.
func (a *Adapter) Input(instance uint32) ([]byte, error) {
	return a.bytes(func(h *C.CiplinkAdapter, out **C.uint8_t, n *C.size_t) C.enum_CiplinkStatus {
		return C.ciplink_adapter_input(h, C.uint32_t(instance), out, n)
	})
}

// Output is an output assembly's latest data and the controller's run bit (false before the first packet and
// after the owner closed or timed out).
func (a *Adapter) Output(instance uint32) (data []byte, run bool, err error) {
	var r C.bool
	data, err = a.bytes(func(h *C.CiplinkAdapter, out **C.uint8_t, n *C.size_t) C.enum_CiplinkStatus {
		return C.ciplink_adapter_output(h, C.uint32_t(instance), out, n, &r)
	})
	return data, bool(r), err
}

// Config is a configuration assembly's data, as the last Forward Open with data sent it.
func (a *Adapter) Config(instance uint32) ([]byte, error) {
	return a.bytes(func(h *C.CiplinkAdapter, out **C.uint8_t, n *C.size_t) C.enum_CiplinkStatus {
		return C.ciplink_adapter_config(h, C.uint32_t(instance), out, n)
	})
}

// AdapterEvent is an event of Adapter.NextEvent.
type AdapterEvent struct {
	// Kind is "opened", "closed" or "timed_out" (with Connection), "output" (with Instance: an output assembly's
	// data or run bit changed; sent once until Output reads it) or "config" (with Instance and Data).
	Kind       string         `json:"event"`
	Connection Object         `json:"connection"`
	Instance   uint32         `json:"instance"`
	Data       []byte         `json:"-"`
}

type adapterEventJSON struct {
	AdapterEvent
	Data *struct {
		Hex string `json:"$bytes"`
	} `json:"data"`
}

// NextEvent waits up to timeout (Forever: until one comes or the adapter stops) for the next event; nil if none
// came.
func (a *Adapter) NextEvent(timeout time.Duration) (*AdapterEvent, error) {
	secs := timeout.Seconds()
	if timeout < 0 {
		secs = -1
	}
	raw, err := adapterJSON[*adapterEventJSON](a, func(h *C.CiplinkAdapter, out **C.char) C.enum_CiplinkStatus {
		return C.ciplink_adapter_next_event(h, C.double(secs), out)
	})
	if err != nil || raw == nil {
		return nil, err
	}
	e := raw.AdapterEvent
	if raw.Data != nil {
		if e.Data, err = hex.DecodeString(raw.Data.Hex); err != nil {
			return nil, err
		}
	}
	return &e, nil
}

// Connections are the open class 1 connections: "kind", "originator", "o_t_rpi" and "t_o_rpi" (seconds),
// "input", "input_size", "output" (nil unless an owner), "output_size", "multicast", "o_t_id" and "t_o_id".
func (a *Adapter) Connections() ([]Object, error) {
	return adapterJSON[[]Object](a, func(h *C.CiplinkAdapter, out **C.char) C.enum_CiplinkStatus {
		return C.ciplink_adapter_connections(h, out)
	})
}

// SetDetail sets the application's status text that device browsers show, such as "station 2".
func (a *Adapter) SetDetail(detail string) error {
	d := cString(detail)
	defer free(d)
	return a.call(func(h *C.CiplinkAdapter) C.enum_CiplinkStatus { return C.ciplink_adapter_set_detail(h, d) })
}

// AdapterStats are the adapter's I/O timing counters.
type AdapterStats struct {
	Produced int64 `json:"produced"` // packets sent
	Late     int64 `json:"late"`     // packets 1 ms or more late
	// MaxLate is the latest packet's lateness.
	MaxLate time.Duration `json:"-"`
}

// Stats are the I/O timing counters.
func (a *Adapter) Stats() (AdapterStats, error) {
	var s AdapterStats
	text, err := adapterJSON[json.RawMessage](a, func(h *C.CiplinkAdapter, out **C.char) C.enum_CiplinkStatus {
		return C.ciplink_adapter_stats(h, out)
	})
	if err != nil {
		return s, err
	}
	var raw struct {
		MaxLate float64 `json:"max_late"`
	}
	if err := json.Unmarshal(text, &s); err != nil {
		return s, err
	}
	if err := json.Unmarshal(text, &raw); err != nil {
		return s, err
	}
	s.MaxLate = seconds(&raw.MaxLate)
	return s, nil
}

// Stop stops the adapter: closes its sockets and joins its threads, and controllers then time out. A goroutine
// waiting in NextEvent gets nil within 0.1 s; later calls fail. Stopping twice is fine.
func (a *Adapter) Stop() error {
	return a.call(func(h *C.CiplinkAdapter) C.enum_CiplinkStatus { return C.ciplink_adapter_stop(h) })
}

// Close stops (if needed) and frees the adapter. Calling it again does nothing.
func (a *Adapter) Close() error {
	_ = a.Stop() // wakes a NextEvent, which holds the read lock
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.h != nil {
		C.ciplink_adapter_free(a.h)
		a.h = nil
	}
	return nil
}
