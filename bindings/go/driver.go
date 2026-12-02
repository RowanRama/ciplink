package ciplink

/*
#include <stdlib.h>
#include "shim.h"
*/
import "C"

import (
	"context"
	"encoding/json"
	"runtime"
	"strings"
	"sync"
	"time"
	"unsafe"
)

// ConnectionState is where a driver's link is.
type ConnectionState int

// The connection states.
const (
	StateClosed       ConnectionState = 0 // never opened, closed, or lost with reconnecting off
	StateConnected    ConnectionState = 1 // opened and not lost since
	StateReconnecting ConnectionState = 2 // lost; reconnecting in the background (requests fail at once meanwhile)
)

func (s ConnectionState) String() string {
	switch s {
	case StateConnected:
		return "connected"
	case StateReconnecting:
		return "reconnecting"
	}
	return "closed"
}

// errClosed is the error of a call on a driver after Close.
var errClosed = newError(StatusInvalidArgument, "ciplink: driver is closed")

// Driver is what every driver kind shares: open and close, reads and writes, subscriptions, connection events and
// diagnostics. Each driver kind (LogixDriver, SLCDriver, CIPDriver, ModbusDriver, S7Driver, S7PlusDriver,
// OPCUADriver) embeds it and adds its own calls.
//
// A driver is safe for concurrent use: calls from many goroutines go through the driver's one request queue, and
// reads queued together are packed into one request. Close it when done to free the native driver.
type Driver struct {
	mu   sync.RWMutex // read-held by every call; Close takes it to free the handle
	h    *C.CiplinkDriver
	path string

	evMu   sync.Mutex
	events chan ConnectionEvent
	queue  *C.cl_queue
	quit   chan struct{} // closed by Close: the event goroutine stops delivering
	evDone chan struct{} // closed by the event goroutine when it ends
}

// newDriver makes a driver with create (a ciplink_*_new) after the ABI check.
func newDriver(path, opts string, create func(path, opts *C.char, out **C.CiplinkDriver) C.enum_CiplinkStatus) (*Driver, error) {
	if err := checkABI(); err != nil {
		return nil, err
	}
	cp, co := cString(path), cString(opts)
	defer free(cp)
	defer free(co)
	var h *C.CiplinkDriver
	if err := callThread(func() C.enum_CiplinkStatus { return create(cp, co, &h) }); err != nil {
		return nil, err
	}
	return &Driver{h: h, path: path}, nil
}

// Path is the path the driver was made with.
func (d *Driver) Path() string { return d.path }

// use runs f with the live handle; errClosed after Close.
func (d *Driver) use(f func(h *C.CiplinkDriver) error) error {
	d.mu.RLock()
	defer d.mu.RUnlock()
	if d.h == nil {
		return errClosed
	}
	return f(d.h)
}

// call runs a C call on the handle and turns a failed status into an *Error with this thread's last message (the
// handle's message could be another goroutine's failure on the same driver).
func (d *Driver) call(f func(h *C.CiplinkDriver) C.enum_CiplinkStatus) error {
	return d.use(func(h *C.CiplinkDriver) error {
		return callThread(func() C.enum_CiplinkStatus { return f(h) })
	})
}

// callJSON runs a C call that returns a JSON string.
func (d *Driver) callJSON(f func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus) (string, error) {
	var text string
	err := d.call(func(h *C.CiplinkDriver) C.enum_CiplinkStatus {
		var out *C.char
		st := f(h, &out)
		text = takeString(out)
		return st
	})
	return text, err
}

// Open connects (for Logix it also reads the controller info and, unless turned off, the tag list). A refused
// connection is a StatusComm error. A driver can be opened again after Disconnect.
func (d *Driver) Open() error {
	return d.call(func(h *C.CiplinkDriver) C.enum_CiplinkStatus { return C.ciplink_open(h) })
}

// Disconnect closes the connection; the driver can be opened again. Queued requests fail with a StatusComm error
// "driver closed", subscriptions end and reconnecting stops; the request in flight finishes first.
func (d *Driver) Disconnect() error {
	return d.call(func(h *C.CiplinkDriver) C.enum_CiplinkStatus { return C.ciplink_close(h) })
}

// Close disconnects and frees the driver; later calls fail. Pending requests fail, subscriptions end and the
// ConnectionEvents channel is closed. Calling it again does nothing.
func (d *Driver) Close() error {
	d.mu.Lock()
	h := d.h
	d.h = nil
	d.mu.Unlock()
	if h == nil {
		return nil
	}
	C.ciplink_driver_free(h) // once it returns no callback of this driver runs again
	d.evMu.Lock()
	defer d.evMu.Unlock()
	if d.queue != nil {
		close(d.quit)
		C.cl_queue_close(d.queue)
		<-d.evDone
		C.cl_queue_free(d.queue)
		d.queue = nil
	}
	return nil
}

// Connected reports whether the session is open.
func (d *Driver) Connected() bool {
	ok := false
	_ = d.use(func(h *C.CiplinkDriver) error { ok = bool(C.ciplink_connected(h)); return nil })
	return ok
}

// ConnectionState is where the driver's link is; it never waits for I/O. A CIPDriver reports connected or closed.
func (d *Driver) ConnectionState() ConnectionState {
	s := StateClosed
	_ = d.use(func(h *C.CiplinkDriver) error {
		s = ConnectionState(C.ciplink_connection_state(h))
		return nil
	})
	return s
}

// SocketTimeout is the timeout of each reply, or Forever when the socket blocks forever.
func (d *Driver) SocketTimeout() (time.Duration, error) {
	var secs C.double
	err := d.call(func(h *C.CiplinkDriver) C.enum_CiplinkStatus { return C.ciplink_socket_timeout(h, &secs) })
	if err != nil || secs < 0 {
		return Forever, err
	}
	return time.Duration(float64(secs) * float64(time.Second)), nil
}

// SetSocketTimeout sets the timeout of each reply (Forever to block forever); it applies to an open connection at
// once. 0 is a StatusInvalidArgument error.
func (d *Driver) SetSocketTimeout(timeout time.Duration) error {
	secs := timeout.Seconds()
	if timeout < 0 {
		secs = -1
	}
	return d.call(func(h *C.CiplinkDriver) C.enum_CiplinkStatus { return C.ciplink_set_socket_timeout(h, C.double(secs)) })
}

// Read reads tags (Logix names such as "udt.member[2]", SLC "N7:0{3}", Modbus "hr0:float32", S7 "DB1.DBW2:INT",
// TIA names, OPC UA NodeIds) and returns one Tag per name, in order. A tag that failed has its Error set; the call
// itself fails only when the whole request does (a lost link, a closed driver), with an *Error.
//
// The read is queued and Read waits for it. When ctx ends first, a read still waiting in the queue is taken back
// (never sent) and Read returns an *Error of StatusCancelled that wraps ctx.Err(); a read already sent finishes
// in the background and Read returns ctx.Err().
func (d *Driver) Read(ctx context.Context, tags ...string) ([]Tag, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	arr, n, release := cStrings(tags)
	defer release()
	var req *C.CiplinkRequest
	err := d.call(func(h *C.CiplinkDriver) C.enum_CiplinkStatus {
		return C.ciplink_read_async(h, arr, n, nil, nil, &req)
	})
	if err != nil {
		return nil, err
	}
	return await(ctx, req)
}

// ReadTag reads one tag: Read with a single name.
func (d *Driver) ReadTag(ctx context.Context, tag string) (Tag, error) {
	r, err := d.Read(ctx, tag)
	if err != nil {
		return Tag{}, err
	}
	return r[0], nil
}

// WriteItem is one tag and value of a Write.
type WriteItem struct {
	Tag   string
	Value any
}

// Write writes tags and returns one Tag per item, in order (Value nil). Values are converted as FormatValue
// describes; one that cannot be is a StatusInvalidArgument error and nothing is written. Writes run in the order
// queued, are never merged and never sent twice. ctx works as for Read: a write already sent may be written.
func (d *Driver) Write(ctx context.Context, items ...WriteItem) ([]Tag, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	text, err := writeJSON(items)
	if err != nil {
		return nil, err
	}
	ct := cString(text)
	defer free(ct)
	var req *C.CiplinkRequest
	err = d.call(func(h *C.CiplinkDriver) C.enum_CiplinkStatus {
		return C.ciplink_write_async(h, ct, nil, nil, &req)
	})
	if err != nil {
		return nil, err
	}
	return await(ctx, req)
}

// WriteTag writes one tag: Write with a single item.
func (d *Driver) WriteTag(ctx context.Context, tag string, value any) (Tag, error) {
	r, err := d.Write(ctx, WriteItem{tag, value})
	if err != nil {
		return Tag{}, err
	}
	return r[0], nil
}

func writeJSON(items []WriteItem) (string, error) {
	var b strings.Builder
	b.WriteByte('[')
	for i, it := range items {
		if i > 0 {
			b.WriteByte(',')
		}
		name, _ := json.Marshal(it.Tag)
		v, err := FormatValue(it.Value)
		if err != nil {
			return "", err
		}
		b.WriteByte('[')
		b.Write(name)
		b.WriteByte(',')
		b.WriteString(v)
		b.WriteByte(']')
	}
	b.WriteByte(']')
	return b.String(), nil
}

type waited struct {
	json string
	err  error
}

// await waits for a queued request and frees it.
func await(ctx context.Context, req *C.CiplinkRequest) ([]Tag, error) {
	done := make(chan waited, 1)
	go func() {
		var out *C.char
		err := callThread(func() C.enum_CiplinkStatus { return C.ciplink_request_wait(req, -1, &out) })
		done <- waited{takeString(out), err}
	}()
	select {
	case w := <-done:
		C.ciplink_request_free(req)
		if w.err != nil {
			return nil, w.err
		}
		return parseTags(w.json)
	case <-ctx.Done():
		cancelled := bool(C.ciplink_request_cancel(req))
		go func() {
			<-done
			C.ciplink_request_free(req)
		}()
		if cancelled {
			return nil, &Error{Status: StatusCancelled, Message: "request cancelled before it was sent: " + ctx.Err().Error(), cause: ctx.Err()}
		}
		return nil, ctx.Err()
	}
}

// SessionStats are a driver's connection diagnostics (Driver.Stats). Frame counters count what went over the
// wire, the driver's own session, Forward Open and keep-alive frames included.
type SessionStats struct {
	State ConnectionState `json:"-"`
	// StateDuration is how long the link has been in State.
	StateDuration time.Duration `json:"-"`
	Requests      int64         `json:"requests"`   // request frames sent
	Replies       int64         `json:"replies"`    // reply frames received
	Errors        int64         `json:"errors"`     // requests that failed as a whole
	Timeouts      int64         `json:"timeouts"`   // request frames without a reply in time
	Rejected      int64         `json:"rejected"`   // requests failed unsent: queue full, deadline, reconnecting, closing
	Reconnects    int64         `json:"reconnects"` // background reconnects that succeeded
	// LastReconnectCause is why the link was last lost ("" if it never was).
	LastReconnectCause string `json:"-"`
	// LastError is the last error a request failed with ("" if none did), at LastErrorTime.
	LastError     string    `json:"-"`
	LastErrorTime time.Time `json:"-"`
	// RTTLast, RTTAvg and RTTMax are round trips of request frames (0 before the first reply).
	RTTLast, RTTAvg, RTTMax time.Duration `json:"-"`
	QueueDepth              int64         `json:"queue_depth"` // requests waiting in the queue now
	// OldestQueued is how long the oldest queued request has waited (0 with an empty queue).
	OldestQueued  time.Duration `json:"-"`
	BytesSent     int64         `json:"bytes_sent"`
	BytesReceived int64         `json:"bytes_received"`
	CRCErrors     int64         `json:"crc_errors"` // Modbus RTU replies with a bad CRC
	BadFrames     int64         `json:"bad_frames"` // Modbus replies malformed, short or from the wrong unit
}

func parseStats(text string) (SessionStats, error) {
	var raw struct {
		State              string   `json:"state"`
		StateSeconds       float64  `json:"state_seconds"`
		LastReconnectCause *string  `json:"last_reconnect_cause"`
		LastError          *string  `json:"last_error"`
		LastErrorTime      *float64 `json:"last_error_time"`
		RTTLast            *float64 `json:"rtt_last"`
		RTTAvg             *float64 `json:"rtt_avg"`
		RTTMax             *float64 `json:"rtt_max"`
		OldestQueued       *float64 `json:"oldest_queued"`
	}
	var s SessionStats
	if err := json.Unmarshal([]byte(text), &s); err != nil {
		return s, err
	}
	if err := json.Unmarshal([]byte(text), &raw); err != nil {
		return s, err
	}
	s.State = parseState(raw.State)
	s.StateDuration = seconds(&raw.StateSeconds)
	s.LastReconnectCause = deref(raw.LastReconnectCause)
	s.LastError = deref(raw.LastError)
	if raw.LastErrorTime != nil {
		s.LastErrorTime = time.UnixMicro(int64(*raw.LastErrorTime * 1e6))
	}
	s.RTTLast, s.RTTAvg, s.RTTMax = seconds(raw.RTTLast), seconds(raw.RTTAvg), seconds(raw.RTTMax)
	s.OldestQueued = seconds(raw.OldestQueued)
	return s, nil
}

func parseState(s string) ConnectionState {
	switch s {
	case "connected":
		return StateConnected
	case "reconnecting":
		return StateReconnecting
	}
	return StateClosed
}

func seconds(s *float64) time.Duration {
	if s == nil {
		return 0
	}
	return time.Duration(*s * float64(time.Second))
}

func deref(s *string) string {
	if s == nil {
		return ""
	}
	return *s
}

// Stats are the driver's connection diagnostics; it never waits for I/O. StatusUnsupported for a CIPDriver.
func (d *Driver) Stats() (SessionStats, error) {
	text, err := d.callJSON(func(h *C.CiplinkDriver, out **C.char) C.enum_CiplinkStatus { return C.ciplink_stats(h, out) })
	if err != nil {
		return SessionStats{}, err
	}
	return parseStats(text)
}

// ResetStats zeroes the counters of Stats and forgets the last error and reconnect cause.
func (d *Driver) ResetStats() error {
	return d.call(func(h *C.CiplinkDriver) C.enum_CiplinkStatus { return C.ciplink_reset_stats(h) })
}

// EventKind is what happened to a driver's link.
type EventKind string

// The connection event kinds.
const (
	EventConnected    EventKind = "connected"
	EventDisconnected EventKind = "disconnected"
	EventReconnecting EventKind = "reconnecting"
)

// ConnectionEvent is a change of a driver's link (Driver.ConnectionEvents).
type ConnectionEvent struct {
	Kind EventKind `json:"event"`
	// Error is, for EventDisconnected, the error that lost the link; for EventReconnecting why the link is still
	// down (the loss for attempt 1, the previous attempt's failure after that).
	Error string `json:"error"`
	// Comm is the kind of that failure when it is a communication failure, else "".
	Comm CommKind `json:"comm"`
	// Attempt is the reconnect attempt number, from 1 (EventReconnecting).
	Attempt int `json:"attempt"`
	// Delay is the wait before this attempt (EventReconnecting).
	Delay time.Duration `json:"-"`
}

func parseEvent(text string) (ConnectionEvent, error) {
	var e ConnectionEvent
	var raw struct {
		Delay *float64 `json:"delay"`
	}
	if err := json.Unmarshal([]byte(text), &e); err != nil {
		return e, err
	}
	if err := json.Unmarshal([]byte(text), &raw); err != nil {
		return e, err
	}
	e.Delay = seconds(raw.Delay)
	return e, nil
}

// eventBuffer is how many events the ConnectionEvents channel holds; more wait in the native queue.
const eventBuffer = 64

// ConnectionEvents is a channel of the driver's link changes: EventConnected on Open and after a reconnect,
// EventDisconnected when an open link is lost, and EventReconnecting before each reconnect attempt. Neither
// Disconnect nor a failed Open sends an event. Call it before Open to see the first EventConnected; every call
// returns the same channel, which Close closes. StatusUnsupported for a CIPDriver.
//
// The library's callback thread only queues each event in C; a goroutine of the binding moves it to the channel,
// so no Go code runs on a library thread. Events wait (unbounded) until received.
func (d *Driver) ConnectionEvents() (<-chan ConnectionEvent, error) {
	d.evMu.Lock()
	defer d.evMu.Unlock()
	if d.events != nil {
		return d.events, nil
	}
	q := C.cl_queue_new()
	if q == nil {
		return nil, newError(StatusPanic, "out of memory")
	}
	if err := d.call(func(h *C.CiplinkDriver) C.enum_CiplinkStatus { return C.cl_queue_attach(h, q) }); err != nil {
		C.cl_queue_free(q)
		return nil, err
	}
	d.queue, d.events = q, make(chan ConnectionEvent, eventBuffer)
	d.quit, d.evDone = make(chan struct{}), make(chan struct{})
	go pumpEvents(q, d.events, d.quit, d.evDone)
	return d.events, nil
}

func pumpEvents(q *C.cl_queue, events chan<- ConnectionEvent, quit <-chan struct{}, done chan<- struct{}) {
	defer close(done)
	defer close(events)
	for {
		p := C.cl_queue_next(q) // blocks in C until an event or cl_queue_close
		if p == nil {
			return
		}
		text := C.GoString(p)
		C.free(unsafe.Pointer(p))
		e, err := parseEvent(text)
		if err != nil {
			continue
		}
		select {
		case events <- e:
		case <-quit: // closing: drain without delivering
		}
	}
}

// Batch is one delivery of a Subscription: the tags that changed since the previous batch (every tag the first
// time), in subscription order.
type Batch struct {
	Tags []Tag
	// Dropped counts changes replaced by a newer one before they were taken: the receiver fell behind, but Tags
	// still has the latest result of every changed tag.
	Dropped int64
}

// Subscription delivers the changes of subscribed tags on C until it ends: Close, or the driver disconnected or
// closed (then Err says why). A failed read or a lost link is a change to each tag's Error (KindComm).
type Subscription struct {
	// C receives the batches; it is closed when the subscription ends.
	C <-chan Batch

	tags []string
	quit chan struct{}
	done chan struct{}
	err  error // set before done closes
	once sync.Once
}

// pollSlice is the longest single native wait of a subscription goroutine, so Close ends it soon.
const pollSlice = 250

// Subscribe reads tags every interval (packed with the driver's other reads) and delivers the tags whose value or
// error changed on the subscription's channel. A slow receiver never falls behind: the binding keeps one pending
// result per tag, the latest, and counts the changes it replaced in Batch.Dropped. StatusUnsupported for a
// CIPDriver.
func (d *Driver) Subscribe(tags []string, opts SubscribeOptions) (*Subscription, error) {
	arr, n, release := cStrings(tags)
	defer release()
	co := cString(opts.json())
	defer free(co)
	var sub *C.CiplinkSubscription
	err := d.call(func(h *C.CiplinkDriver) C.enum_CiplinkStatus {
		return C.ciplink_subscribe(h, arr, n, co, nil, nil, &sub)
	})
	if err != nil {
		return nil, err
	}
	ch := make(chan Batch)
	s := &Subscription{C: ch, tags: append([]string(nil), tags...), quit: make(chan struct{}), done: make(chan struct{})}
	go s.pump(sub, ch)
	return s, nil
}

func (s *Subscription) pump(sub *C.CiplinkSubscription, ch chan<- Batch) {
	runtime.LockOSThread() // ciplink_last_error(NULL) is per thread
	defer runtime.UnlockOSThread()
	defer close(s.done)
	defer close(ch)
	defer C.ciplink_subscription_free(sub)
	for {
		select {
		case <-s.quit:
			return
		default:
		}
		var out *C.char
		st := C.ciplink_subscription_next(sub, pollSlice, &out)
		switch st {
		case C.CIPLINK_STATUS_OK:
		case C.CIPLINK_STATUS_TIMEOUT:
			continue
		default:
			s.err = newError(Status(st), takeString(C.ciplink_last_error(nil)))
			return
		}
		b, err := parseBatch(takeString(out))
		if err != nil {
			s.err = err
			return
		}
		select {
		case ch <- b:
		case <-s.quit:
			return
		}
	}
}

func parseBatch(text string) (Batch, error) {
	var raw struct {
		Results []rawTag `json:"results"`
		Dropped int64    `json:"dropped"`
	}
	if err := json.Unmarshal([]byte(text), &raw); err != nil {
		return Batch{}, err
	}
	tags, err := rawTags(raw.Results)
	return Batch{Tags: tags, Dropped: raw.Dropped}, err
}

// Tags are the subscribed tags, in order.
func (s *Subscription) Tags() []string { return s.tags }

// Close unsubscribes; once it returns no batch is delivered and C is closed. Calling it again does nothing.
func (s *Subscription) Close() error {
	s.once.Do(func() { close(s.quit) })
	<-s.done
	return nil
}

// Err is why the subscription ended by itself (a StatusComm *Error once the driver disconnected or closed), nil
// while it runs or after Close.
func (s *Subscription) Err() error {
	select {
	case <-s.done:
		return s.err
	default:
		return nil
	}
}
