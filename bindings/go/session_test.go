package ciplink

import (
	"context"
	"errors"
	"fmt"
	"math"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"
)

type readResult struct {
	tags []Tag
	err  error
}

// goRead starts a read on its own goroutine.
func goRead(ctx context.Context, d *Driver, tags ...string) <-chan readResult {
	ch := make(chan readResult, 1)
	go func() {
		r, err := d.Read(ctx, tags...)
		ch <- readResult{r, err}
	}()
	return ch
}

func goWrite(ctx context.Context, d *Driver, items ...WriteItem) <-chan readResult {
	ch := make(chan readResult, 1)
	go func() {
		r, err := d.Write(ctx, items...)
		ch <- readResult{r, err}
	}()
	return ch
}

func TestConcurrentReadsArePacked(t *testing.T) {
	s := logixSim(t)
	plc := openLogix(t, LogixOptions{})
	ctx := testCtx(t)
	must(plc.Write(ctx, WriteItem{"uint1", 11}, WriteItem{"usint1", 22}))
	s.withFault(t, `{"delay_ms": 50}`, func() {
		before := s.requests(t)
		var results []<-chan readResult
		for i := 0; i < 40; i++ {
			if i%2 == 0 {
				results = append(results, goRead(ctx, plc.Driver, "uint1"))
			} else {
				results = append(results, goRead(ctx, plc.Driver, "usint1", "uint1"))
			}
		}
		for i, ch := range results {
			r := receive(t, ch, "a read")
			ok(t, r.err)
			want := []any{int64(11)}
			if i%2 == 1 {
				want = []any{int64(22), int64(11)}
			}
			var got []any
			for _, tag := range r.tags {
				got = append(got, tag.Value)
			}
			equal(t, got, want)
		}
		if sent := s.requests(t) - before; sent >= 40 {
			t.Fatalf("40 reads queued together took %d requests", sent)
		}
	})
}

func TestWriteThenReadReadsTheWrite(t *testing.T) {
	plc := openLogix(t, LogixOptions{})
	ctx := testCtx(t)
	for v := 1; v <= 3; v++ {
		w := goWrite(ctx, plc.Driver, WriteItem{"uint1", v}, WriteItem{"usint1", v + 10})
		ok(t, receive(t, w, "the write").err)
		r := must(plc.Read(ctx, "uint1", "usint1"))
		equal(t, []any{r[0].Value, r[1].Value}, []any{int64(v), int64(v + 10)})
	}
}

func TestCancellingAQueuedRequestTakesItBack(t *testing.T) {
	s := logixSim(t)
	plc := openLogix(t, LogixOptions{})
	ctx := testCtx(t)
	before := must(plc.ReadTag(ctx, "dint_ary[6]")).Value.(int64)
	// a long hold, so queueing and cancelling the write fits in it
	s.withFault(t, `{"delay_ms": 2000}`, func() {
		sent := s.requests(t)
		read := goRead(ctx, plc.Driver, "dint1")
		eventually(t, "the read to reach the simulator", func() bool { return s.requests(t) > sent })
		// the read is in flight (held by the delay), so the write waits in the queue behind it
		wctx, cancel := context.WithCancel(ctx)
		write := goWrite(wctx, plc.Driver, WriteItem{"dint_ary[6]", before + 1})
		eventually(t, "the write to be queued", func() bool {
			st := must(plc.Stats())
			return st.QueueDepth > 0
		})
		cancel()
		w := receive(t, write, "the cancelled write")
		if !errors.Is(w.err, context.Canceled) || !errors.Is(w.err, StatusCancelled) {
			t.Fatalf("cancelled write: %v", w.err)
		}
		ok(t, receive(t, read, "the read in flight").err)
	})
	equal(t, must(plc.ReadTag(ctx, "dint_ary[6]")).Value, before)

	// a context already done queues nothing
	done, cancel := context.WithCancel(ctx)
	cancel()
	if _, err := plc.Read(done, "dint1"); !errors.Is(err, context.Canceled) {
		t.Fatalf("read with a done context: %v", err)
	}
}

// Failed calls on one driver from several goroutines each get their own message.
func TestConcurrentFailuresKeepTheirOwnMessage(t *testing.T) {
	plc := openLogix(t, LogixOptions{})
	ctx := testCtx(t)
	var wg sync.WaitGroup
	errs := make(chan string, 2)
	check := func(fail func() error, want string) {
		defer wg.Done()
		for i := 0; i < 2000; i++ {
			var e *Error
			if !errors.As(fail(), &e) || !strings.Contains(e.Message, want) {
				errs <- fmt.Sprintf("wanted a message with %q, got %v", want, e)
				return
			}
		}
	}
	wg.Add(2)
	go check(func() error { return plc.SetSocketTimeout(0) }, "socket_timeout")
	go check(func() error { _, err := plc.Read(ctx, string([]byte{0xff})); return err }, "UTF-8")
	wg.Wait()
	close(errs)
	for e := range errs {
		t.Fatal(e)
	}
}

func TestABIVersionMatchesTheLibrary(t *testing.T) {
	equal(t, LibraryABIVersion(), uint32(ABIVersion))
	ok(t, checkABI())
	e := wantStatus(t, abiMismatch(ABIVersion+1, ABIVersion), StatusUnsupported)
	equal(t, e.Message, fmt.Sprintf("ciplink library ABI %d, Go package expects %d", ABIVersion+1, ABIVersion))
}

// The package's copy of ciplink.h (in the module, for builds outside this repository) is the generated one.
func TestVendoredHeaderIsTheGeneratedOne(t *testing.T) {
	norm := func(b []byte) string { return strings.ReplaceAll(string(b), "\r\n", "\n") }
	generated := must(os.ReadFile(filepath.Join(repo, "crates", "ciplink-ffi", "include", "ciplink.h")))
	vendored := must(os.ReadFile(filepath.Join("include", "ciplink.h")))
	if norm(generated) != norm(vendored) {
		t.Fatal("bindings/go/include/ciplink.h differs from crates/ciplink-ffi/include/ciplink.h: copy it over")
	}
}

func TestSubscriptionDeliversChangesUntilClosed(t *testing.T) {
	plc := openLogix(t, LogixOptions{})
	ctx := testCtx(t)
	must(plc.Write(ctx, WriteItem{"uint1", 100}, WriteItem{"usint1", 200}))
	sub := must(plc.Subscribe([]string{"uint1", "usint1"}, SubscribeOptions{Interval: 50 * time.Millisecond}))
	equal(t, sub.Tags(), []string{"uint1", "usint1"})
	first := receive(t, sub.C, "the first batch")
	equal(t, []any{first.Tags[0].Value, first.Tags[1].Value}, []any{int64(100), int64(200)})
	equal(t, first.Dropped, int64(0))

	must(plc.WriteTag(ctx, "uint1", 101))
	next := receive(t, sub.C, "the change")
	equal(t, len(next.Tags), 1)
	equal(t, []any{next.Tags[0].Name, next.Tags[0].Value}, []any{"uint1", int64(101)})

	ok(t, sub.Close())
	if _, open := <-sub.C; open {
		t.Fatal("a batch after Close")
	}
	ok(t, sub.Err())
	ok(t, sub.Close()) // twice is fine
}

func TestSubscriptionEndsWhenTheDriverDisconnects(t *testing.T) {
	plc := openLogix(t, LogixOptions{})
	ctx := testCtx(t)
	must(plc.WriteTag(ctx, "uint1", 1))
	sub := must(plc.Subscribe([]string{"uint1"}, SubscribeOptions{Interval: 50 * time.Millisecond}))
	defer sub.Close()
	var seen []any
	deadline := time.After(long)
batches:
	for {
		select {
		case b, open := <-sub.C:
			if !open {
				break batches
			}
			ok(t, b.Tags[0].Err())
			seen = append(seen, b.Tags[0].Value)
			if len(seen) == 1 {
				must(plc.WriteTag(ctx, "uint1", 2))
			} else {
				ok(t, plc.Disconnect()) // ends the subscription: the channel closes
			}
		case <-deadline:
			t.Fatal("timed out waiting for the subscription to end")
		}
	}
	equal(t, seen, []any{int64(1), int64(2)})
	wantStatus(t, sub.Err(), StatusComm)
	ok(t, plc.Open()) // the driver can be opened again
	ok(t, must(plc.ReadTag(ctx, "uint1")).Err())
}

func TestSlowSubscriberGetsTheLatestValueAndADropCount(t *testing.T) {
	plc := openLogix(t, LogixOptions{})
	ctx := testCtx(t)
	must(plc.WriteTag(ctx, "dint_ary[4]", 0))
	sub := must(plc.Subscribe([]string{"dint_ary[4]"}, SubscribeOptions{Interval: 20 * time.Millisecond}))
	defer sub.Close()
	receive(t, sub.C, "the first batch")
	// several changes while nobody receives: the native buffer keeps the latest and counts the ones it replaced
	for v := 1; v <= 5; v++ {
		must(plc.WriteTag(ctx, "dint_ary[4]", v))
		after := must(plc.Stats()).Replies
		eventually(t, "a poll after the write", func() bool { return must(plc.Stats()).Replies > after })
	}
	var dropped int64
	for {
		b := receive(t, sub.C, "a batch")
		dropped += b.Dropped
		if b.Tags[0].Value == int64(5) {
			break
		}
	}
	if dropped == 0 {
		t.Fatal("no change counted as dropped")
	}
}

func TestLogHandlerGetsTheHexDumpUntilRemoved(t *testing.T) {
	var mu sync.Mutex
	var lines []string
	addr := logixSim(t).addr
	ok(t, SetLogHandler(LogDebug, func(r LogRecord) {
		if r.Level == LogDebug && r.Target == "ciplink::traffic" {
			mu.Lock()
			lines = append(lines, r.Message)
			mu.Unlock()
		}
	}))
	plc := openLogix(t, LogixOptions{SessionOptions: SessionOptions{HexDump: true}})
	ok(t, must(plc.ReadTag(testCtx(t), "dint1")).Err())
	eventually(t, "a hex dump line", func() bool {
		mu.Lock()
		defer mu.Unlock()
		for _, l := range lines {
			if strings.Contains(l, addr) && strings.Contains(l, ">>>") {
				return true
			}
		}
		return false
	})
	ok(t, SetLogHandler(LogOff, nil))
	// the old handler has had its last record once SetLogHandler returned
	mu.Lock()
	count := len(lines)
	mu.Unlock()
	ok(t, must(plc.ReadTag(testCtx(t), "dint1")).Err())
	mu.Lock()
	equal(t, len(lines), count)
	mu.Unlock()
	wantStatus(t, SetLogHandler(LogLevel(9), func(LogRecord) {}), StatusInvalidArgument)
}

func TestConnectionEventsReportALostLinkAndTheReconnect(t *testing.T) {
	s := logixSim(t)
	plc := must(NewLogix(s.addr, LogixOptions{SessionOptions: SessionOptions{ReconnectMin: 20 * time.Millisecond}}))
	events := must(plc.ConnectionEvents())
	equal(t, plc.ConnectionState(), StateClosed)
	ok(t, plc.Open())
	equal(t, receive(t, events, "connected").Kind, EventConnected)
	equal(t, plc.ConnectionState(), StateConnected)

	s.command(t, `{"cmd": "fault", "fault": {"close_connections": true}}`)
	_, err := plc.Read(testCtx(t), "uint1")
	wantStatus(t, err, StatusComm)

	e := receive(t, events, "disconnected")
	equal(t, e.Kind, EventDisconnected)
	equal(t, e.Comm, CommLost)
	if e.Error == "" {
		t.Fatal("no error")
	}
	r := receive(t, events, "reconnecting")
	equal(t, []any{r.Kind, r.Attempt, r.Delay, r.Error}, []any{EventReconnecting, 1, 20 * time.Millisecond, e.Error})
	equal(t, receive(t, events, "connected again").Kind, EventConnected)
	eventually(t, "the connected state", func() bool { return plc.ConnectionState() == StateConnected })
	ok(t, must(plc.ReadTag(testCtx(t), "uint1")).Err())

	ok(t, plc.Disconnect())
	equal(t, plc.ConnectionState(), StateClosed)
	ok(t, plc.Close())
	// Disconnect sent no event, and Close closed the channel
	if e, open := <-events; open {
		t.Fatalf("event after Disconnect: %v", e)
	}
	wantStatus(t, plc.Open(), StatusInvalidArgument)
}

func TestEventAndCommKindsParse(t *testing.T) {
	tag := must(parseTag(`{"tag":"a","value":null,"type":null,"error":{"message":"m","kind":"comm","status":null,"ext":null,"comm":"timeout"}}`))
	if !errors.Is(tag.Err(), KindComm) || !errors.Is(tag.Err(), CommTimeout) || errors.Is(tag.Err(), CommLost) {
		t.Fatalf("kinds of %v", tag.Error)
	}
	equal(t, must(parseTag(`{"tag":"a","value":1,"type":"DINT","error":null}`)).Err(), nil)
	e := must(parseEvent(`{"event":"reconnecting","attempt":2,"delay":0.2,"error":"x","comm":"refused"}`))
	equal(t, e, ConnectionEvent{Kind: EventReconnecting, Error: "x", Comm: CommRefused, Attempt: 2, Delay: 200 * time.Millisecond})
	equal(t, must(parseEvent(`{"event":"connected"}`)).Comm, CommKind(""))
}

func TestStatsCountRequestsATimeoutAndAReconnect(t *testing.T) {
	s := logixSim(t)
	plc := openLogix(t, LogixOptions{SessionOptions: SessionOptions{SocketTimeout: 300 * time.Millisecond,
		ReconnectMin: 20 * time.Millisecond, HexDump: true}})
	ctx := testCtx(t)
	ok(t, must(plc.ReadTag(ctx, "uint1")).Err())
	st := must(plc.Stats())
	equal(t, st.State, StateConnected)
	if st.Requests == 0 || st.Replies != st.Requests || st.BytesSent == 0 || st.RTTAvg > st.RTTMax {
		t.Fatalf("stats %+v", st)
	}
	equal(t, []int64{st.Errors, st.Reconnects}, []int64{0, 0})
	equal(t, st.LastError, "")
	equal(t, st.OldestQueued, time.Duration(0))

	// the dropped reply times out, fails the read and loses the link, which reconnects
	s.command(t, `{"cmd": "fault", "fault": {"drop_replies": 1}}`)
	_, err := plc.Read(ctx, "uint1")
	e := wantStatus(t, err, StatusComm)
	st = must(plc.Stats())
	equal(t, []int64{st.Errors, st.Timeouts}, []int64{1, 1})
	equal(t, st.LastError, e.Message)
	if st.LastErrorTime.IsZero() || st.LastReconnectCause == "" {
		t.Fatalf("stats %+v", st)
	}
	eventually(t, "the reconnect", func() bool { return must(plc.Stats()).Reconnects == 1 })
	ok(t, plc.ResetStats())
	st = must(plc.Stats())
	equal(t, []int64{st.Requests, st.Reconnects}, []int64{0, 0})
}

func TestMaxQueueFailsARequestBeyondIt(t *testing.T) {
	s := logixSim(t)
	plc := openLogix(t, LogixOptions{SessionOptions: SessionOptions{MaxQueue: 1}})
	ctx := testCtx(t)
	s.withFault(t, `{"delay_ms": 1000}`, func() {
		sent := s.requests(t)
		inFlight := goRead(ctx, plc.Driver, "uint1")
		eventually(t, "the read to reach the simulator", func() bool { return s.requests(t) > sent })
		queued := goWrite(ctx, plc.Driver, WriteItem{"uint1", 1})
		eventually(t, "the write to be queued", func() bool { return must(plc.Stats()).QueueDepth == 1 })
		_, err := plc.Read(ctx, "uint1")
		e := wantStatus(t, err, StatusComm)
		equal(t, e.Message, "request queue full: 1 requests waiting")
		ok(t, receive(t, inFlight, "the read in flight").err)
		ok(t, receive(t, queued, "the queued write").err)
	})
}

func TestRequestDeadlineFailsARequestThatWaitedTooLong(t *testing.T) {
	s := logixSim(t)
	plc := openLogix(t, LogixOptions{SessionOptions: SessionOptions{RequestDeadline: 200 * time.Millisecond}})
	ctx := testCtx(t)
	s.withFault(t, `{"delay_ms": 1000}`, func() {
		// the write runs alone for at least 1 s; the read queued behind it waits that long
		sent := s.requests(t)
		write := goWrite(ctx, plc.Driver, WriteItem{"uint1", 5})
		eventually(t, "the write to reach the simulator", func() bool { return s.requests(t) > sent })
		_, err := plc.Read(ctx, "uint1")
		e := wantStatus(t, err, StatusComm)
		if !strings.HasPrefix(e.Message, "request waited longer than its deadline") {
			t.Fatalf("message %q", e.Message)
		}
		ok(t, receive(t, write, "the write").err)
	})
}

func TestRequestsFailFastWhileReconnecting(t *testing.T) {
	s := logixSim(t)
	// a long first wait keeps the driver reconnecting
	plc := openLogix(t, LogixOptions{SessionOptions: SessionOptions{ReconnectMin: 5 * time.Second, ReconnectMax: 5 * time.Second}})
	s.command(t, `{"cmd": "fault", "fault": {"close_connections": true}}`)
	_, err := plc.Read(testCtx(t), "uint1")
	wantStatus(t, err, StatusComm)
	eventually(t, "the reconnecting state", func() bool { return plc.ConnectionState() == StateReconnecting })
	_, err = plc.Read(testCtx(t), "uint1")
	if e := wantStatus(t, err, StatusComm); !strings.HasPrefix(e.Message, "not connected, reconnecting") {
		t.Fatalf("message %q", e.Message)
	}
	ok(t, plc.Disconnect()) // stops reconnecting
	equal(t, plc.ConnectionState(), StateClosed)
}

func TestDisconnectWithPendingWorkFailsTheQueuedRequests(t *testing.T) {
	s := logixSim(t)
	plc := openLogix(t, LogixOptions{})
	ctx := testCtx(t)
	// a long hold, so queueing both requests fits in it (Disconnect lets the read in flight finish)
	s.withFault(t, `{"delay_ms": 2000}`, func() {
		before := s.requests(t)
		inFlight := goRead(ctx, plc.Driver, "uint1")
		eventually(t, "the read to reach the simulator", func() bool { return s.requests(t) > before })
		queuedWrite := goWrite(ctx, plc.Driver, WriteItem{"uint1", 1})
		queuedRead := goRead(ctx, plc.Driver, "uint1")
		eventually(t, "both to be queued", func() bool { return must(plc.Stats()).QueueDepth == 2 })
		ok(t, plc.Disconnect())
		ok(t, receive(t, inFlight, "the read in flight").err)
		for _, q := range []<-chan readResult{queuedWrite, queuedRead} {
			e := wantStatus(t, receive(t, q, "a queued request").err, StatusComm)
			if !strings.Contains(e.Message, "driver closed") {
				t.Fatalf("message %q", e.Message)
			}
		}
	})
	ok(t, plc.Open())
	ok(t, must(plc.ReadTag(ctx, "uint1")).Err())
}

func TestCloseWithPendingWorkCompletesEveryRequest(t *testing.T) {
	s := logixSim(t)
	plc := openLogix(t, LogixOptions{})
	ctx := testCtx(t)
	var results []<-chan readResult
	s.withFault(t, `{"delay_ms": 200}`, func() {
		for i := 0; i < 5; i++ {
			results = append(results, goRead(ctx, plc.Driver, "uint1"), goWrite(ctx, plc.Driver, WriteItem{"uint1", i}))
		}
		eventually(t, "requests to be queued", func() bool { return must(plc.Stats()).QueueDepth > 0 })
		ok(t, plc.Close())
		failed := 0
		for _, ch := range results {
			r := receive(t, ch, "a request")
			if r.err != nil {
				if !errors.Is(r.err, StatusComm) && !errors.Is(r.err, StatusInvalidArgument) {
					t.Fatalf("request: %v", r.err)
				}
				failed++
			}
		}
		if failed == 0 {
			t.Fatal("no request failed")
		}
	})
}

func TestSLCSessionsWork(t *testing.T) {
	slc := must(NewSLC(slcSim(t).addr, SLCOptions{}))
	defer slc.Close()
	ok(t, slc.Open())
	ctx := testCtx(t)
	ok(t, must(slc.WriteTag(ctx, "N7:0", 42)).Err())
	a, b := goRead(ctx, slc.Driver, "N7:0"), goRead(ctx, slc.Driver, "N7:0", "N7:1")
	equal(t, receive(t, a, "a").tags[0].Value, int64(42))
	equal(t, receive(t, b, "b").tags[0].Value, int64(42))
	sub := must(slc.Subscribe([]string{"N7:0"}, SubscribeOptions{Interval: 50 * time.Millisecond}))
	defer sub.Close()
	equal(t, receive(t, sub.C, "the first batch").Tags[0].Value, int64(42))
	equal(t, slc.ConnectionState(), StateConnected)
}

func TestValuesRoundTripEveryForm(t *testing.T) {
	v := Struct{
		{"a", int64(-5)},
		{"b", []any{true, 1.5, "x\"\n", nil}},
		{"c", []byte{0x00, 0xab}},
		{"d", uint64(math.MaxUint64)},
		{"e", math.Inf(-1)},
		{"f", int64(math.MinInt64)},
		{"g", 2.0},
	}
	text := must(FormatValue(v))
	if !strings.Contains(text, `{"$bytes":"00ab"}`) || !strings.Contains(text, `"g":2.0`) {
		t.Fatalf("json %s", text)
	}
	equal(t, must(ParseValue(text)), v)
	nan := must(ParseValue(must(FormatValue(math.NaN()))))
	if !math.IsNaN(nan.(float64)) {
		t.Fatal("NaN")
	}
	equal(t, must(ParseValue("2.0")), 2.0)
	equal(t, must(ParseValue("1e3")), 1000.0)
	equal(t, must(ParseValue("2")), int64(2))
	equal(t, must(FormatValue(1e20)), "1e+20")
	equal(t, must(FormatValue(float32(0.1))), "0.1")
	equal(t, must(FormatValue([]int16{1, -2})), "[1,-2]")
	equal(t, must(FormatValue(map[string]int{"b": 2, "a": 1})), `{"a":1,"b":2}`)
	_, err := FormatValue(struct{}{})
	wantStatus(t, err, StatusInvalidArgument)
	_, err = FormatValue(map[int]int{1: 2})
	wantStatus(t, err, StatusInvalidArgument)
}
