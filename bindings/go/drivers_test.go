package ciplink

import (
	"errors"
	"fmt"
	"math"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"
)

// ---------------------------------------------------------------------------------------------------- Modbus

// Modbus TCP and RTU over TCP (the way a serial gateway frames it), so RTU is tested without a serial port.
func modbusPaths(t testing.TB) (tcp, rtu, mapFile string) {
	tcp = "tcp://" + startSim(t, "example_modbus.json", 0, "--framing", "mbap").addr
	rtu = "rtu+tcp://" + startSim(t, "example_modbus.json", 0, "--framing", "rtu").addr
	return tcp, rtu, filepath.Join(repo, "tools", "sim", "example_modbus_map.csv")
}

func openModbus(t testing.TB, path, mapFile string) *ModbusDriver {
	t.Helper()
	mb := must(NewModbus(path, ModbusOptions{MapFile: mapFile, SessionOptions: SessionOptions{SocketTimeout: 500 * time.Millisecond}}))
	t.Cleanup(func() { _ = mb.Close() })
	ok(t, mb.Open())
	return mb
}

func TestModbusReadsMapTagsAndAddressesInBothFramings(t *testing.T) {
	tcp, rtu, mapFile := modbusPaths(t)
	for _, path := range []string{tcp, rtu} {
		mb := openModbus(t, path, mapFile)
		r := must(mb.Read(testCtx(t), "Pump1_Speed", "Totals", "Recipe", "Tank_Level", "Pump1_Fault", "hr0", "Nope"))
		if math.Abs(r[0].Value.(float64)-123.456) > 1e-4 || r[0].Type != "REAL" {
			t.Fatalf("Pump1_Speed %v", r[0])
		}
		equal(t, r[1].Value.([]any)[:3], []any{int64(120), int64(135), int64(99)}) // Totals[3] is the write test's
		equal(t, r[2].Value, "MIX-A")
		if math.Abs(r[3].Value.(float64)-52.3) > 1e-9 {
			t.Fatalf("Tank_Level %v", r[3])
		}
		equal(t, r[4].Value, true)
		equal(t, r[5].Value, int64(59769))
		equal(t, r[6].Error.Kind, KindNotFound)
	}
}

func TestModbusWritesCoilsRegistersAndABit(t *testing.T) {
	tcp, _, mapFile := modbusPaths(t)
	mb := openModbus(t, tcp, mapFile)
	ctx := testCtx(t)
	w := must(mb.Write(ctx, WriteItem{"Totals[3]", 9}, WriteItem{"Horn", true}, WriteItem{"hr710:float32:badc", float32(3.5)},
		WriteItem{"co60", true}))
	for _, tag := range w {
		ok(t, tag.Err())
	}
	equal(t, must(mb.WriteTag(ctx, "Drive_Status", 1)).Error.Kind, KindAccess)
	if must(mb.WriteTag(ctx, "Pump1_Fault", true)).OK() {
		t.Fatal("wrote a discrete input")
	}
	r := must(mb.Read(ctx, "Totals[3]", "Horn", "hr710:float32:badc", "co60", "hr301"))
	equal(t, []any{r[0].Value, r[1].Value, r[2].Value, r[3].Value}, []any{int64(9), true, 3.5, true})
	equal(t, r[4].Value.(int64)&0x10, int64(0x10))
}

func TestModbusTagsDeviceInfoAndSendPDU(t *testing.T) {
	_, rtu, mapFile := modbusPaths(t)
	mb := openModbus(t, rtu, mapFile)
	tags := must(mb.Tags())
	equal(t, len(tags), 10)
	equal(t, []string{tags[0].Name, tags[0].Description, tags[0].Type, *tags[0].Order},
		[]string{"Pump1_Speed", "Pump 1 speed setpoint", "float32", "CDAB"})
	equal(t, tags[3].CIPType, "LREAL")
	equal(t, *tags[8].Bit, 4)

	info := must(mb.DeviceInfo(-1))
	equal(t, []string{info.VendorName, info.ProductCode, info.VendorURL}, []string{"ciplink", "SIM-MB", ""})
	_, err := mb.DeviceInfo(2)
	wantStatus(t, err, StatusResponse)

	equal(t, must(mb.SendPDU(-1, []byte{3, 0, 0, 0, 1})), []byte{3, 2, 0xE9, 0x79})
	_, err = mb.SendPDU(-1, []byte{3, 0x01, 0xF4, 0, 1}) // holding 500 is a hole: exception 02
	wantStatus(t, err, StatusResponse)
}

func TestModbusSessionsSubscriptionsAndEvents(t *testing.T) {
	tcp, _, mapFile := modbusPaths(t)
	mb := must(NewModbus(tcp, ModbusOptions{MapFile: mapFile}))
	defer mb.Close()
	events := must(mb.ConnectionEvents())
	ok(t, mb.Open())
	equal(t, receive(t, events, "connected").Kind, EventConnected)
	ctx := testCtx(t)
	ok(t, must(mb.WriteTag(ctx, "co70", false)).Err())
	equal(t, must(mb.ReadTag(ctx, "co70")).Value, false)

	sub := must(mb.Subscribe([]string{"co70"}, SubscribeOptions{Interval: 20 * time.Millisecond}))
	equal(t, receive(t, sub.C, "the first value").Tags[0].Value, false)
	must(mb.WriteTag(ctx, "co70", true))
	equal(t, receive(t, sub.C, "the change").Tags[0].Value, true)
	ok(t, sub.Close())
	equal(t, mb.ConnectionState(), StateConnected)
	ok(t, mb.Disconnect())
	equal(t, mb.ConnectionState(), StateClosed)
}

func TestModbusOptionsAreChecked(t *testing.T) {
	tcp, _, _ := modbusPaths(t)
	mb := must(NewModbus(tcp, ModbusOptions{}))
	defer mb.Close()
	equal(t, must(mb.SocketTimeout()), time.Second)
	ok(t, mb.SetSocketTimeout(2*time.Second))
	equal(t, must(mb.SocketTimeout()), 2*time.Second)
	wantStatus(t, mb.SetSocketTimeout(Forever), StatusInvalidArgument)
	equal(t, len(must(mb.Tags())), 0)

	_, err := NewModbus(tcp, ModbusOptions{WordOrder: "XYZW"})
	wantStatus(t, err, StatusInvalidArgument)
	_, err = NewModbus(tcp, ModbusOptions{MaxRegisters: 126})
	wantStatus(t, err, StatusRequest)
	_, err = NewModbus("udp://127.0.0.1", ModbusOptions{})
	wantStatus(t, err, StatusRequest)
	// keep-alive on a serial port is allowed (the port is not opened here)
	serial := must(NewModbus("rtu://COM9?baud=19200&parity=E", ModbusOptions{SessionOptions: SessionOptions{KeepAlive: 5 * time.Second}}))
	ok(t, serial.Close())

	equal(t, ModbusOptions{MapFile: "m.csv", WordOrder: "CDAB", SessionOptions: SessionOptions{KeepAlive: Forever}}.json(),
		`{"keep_alive":null,"map_file":"m.csv","word_order":"CDAB"}`)
	equal(t, ModbusOptions{}.json(), `{}`)
}

// ---------------------------------------------------------------------------------------------------- classic S7

func s7Sim(t testing.TB) *sim { return startSim(t, "example_s7.json", 0) }

func TestS7ReadsAndWritesAddresses(t *testing.T) {
	s := s7Sim(t)
	plc := must(NewS7(s.addr, S7Options{}))
	defer plc.Close()
	equal(t, must(plc.PDUSize()), 0)
	ok(t, plc.Open())
	equal(t, must(plc.PDUSize()), 480)
	ctx := testCtx(t)
	r := must(plc.Read(ctx, "DB1.DBD0:REAL", "DB1.DBW4:INT", "DB1.DBB6:STRING[10]", "MW10", "I0.1", "DB9.DBW0"))
	equal(t, []any{r[0].Value, r[0].Type, r[1].Value, r[2].Value, r[3].Value, r[3].Type, r[4].Value},
		[]any{1.5, "REAL", int64(-300), "abc", int64(7), "WORD", true})
	equal(t, r[5].Error.Kind, KindNotFound)

	w := must(plc.Write(ctx, WriteItem{"DB1.DBW200:INT", -2}, WriteItem{"MW50", "x"}))
	ok(t, w[0].Err())
	equal(t, w[1].Error.Kind, KindBadValue)
	equal(t, s.command(t, `{"cmd": "bytes", "area": "DB", "db": 1, "start": 200, "count": 2}`), []any{255.0, 254.0})

	cpu := must(plc.PLCInfo())
	equal(t, []any{cpu.OrderNumber, cpu.Firmware, cpu.PDUSize}, []any{"6ES7 000-0SIM0-0AB0", "V3.2.6", 480})
	equal(t, must(plc.SocketTimeout()), 5*time.Second)
	_, err := NewS7(s.addr, S7Options{Slot: Int(40)})
	wantStatus(t, err, StatusRequest)

	// slot 0 and local TSAP 0 can be asked for; nil keeps the library's defaults
	equal(t, S7Options{Slot: Int(0), LocalTSAP: Int(0)}.json(), `{"local_tsap":0,"slot":0}`)
	equal(t, S7Options{}.json(), `{}`)
}

func TestS7SessionsSubscriptionsAndReconnect(t *testing.T) {
	s := s7Sim(t)
	plc := must(NewS7(s.addr, S7Options{SessionOptions: SessionOptions{ReconnectMin: 50 * time.Millisecond}}))
	defer plc.Close()
	events := must(plc.ConnectionEvents())
	ok(t, plc.Open())
	equal(t, receive(t, events, "connected").Kind, EventConnected)
	ctx := testCtx(t)
	read, write := goRead(ctx, plc.Driver, "MW10"), goWrite(ctx, plc.Driver, WriteItem{"MW60", 5})
	equal(t, receive(t, read, "the read").tags[0].Value, int64(7))
	ok(t, receive(t, write, "the write").tags[0].Err())

	sub := must(plc.Subscribe([]string{"MW60"}, SubscribeOptions{Interval: 50 * time.Millisecond}))
	equal(t, receive(t, sub.C, "the first value").Tags[0].Value, int64(5))
	s.command(t, `{"cmd": "set_bytes", "area": "M", "start": 60, "values": [0, 6]}`)
	equal(t, receive(t, sub.C, "the change").Tags[0].Value, int64(6))
	ok(t, sub.Close())

	s.command(t, `{"cmd": "fault", "fault": {"close_connections": true}}`)
	_, _ = plc.Read(ctx, "MW10") // finds the link gone; the driver reconnects in the background
	equal(t, receive(t, events, "disconnected").Kind, EventDisconnected)
	for e := receive(t, events, "reconnecting"); e.Kind != EventConnected; e = receive(t, events, "connected") {
		equal(t, e.Kind, EventReconnecting)
	}
	equal(t, plc.ConnectionState(), StateConnected)
	equal(t, must(plc.ReadTag(ctx, "MW60")).Value, int64(6))
}

// ---------------------------------------------------------------------------------------------------- S7comm-plus

func s7PlusSim(t testing.TB) (*sim, string) {
	s := startSim(t, "example_s7plus.json", 1)
	return s, strings.TrimPrefix(s.lines[0], "fingerprint ")
}

func openS7Plus(t testing.TB, opts S7PlusOptions) *S7PlusDriver {
	t.Helper()
	s, _ := s7PlusSim(t)
	plc := must(NewS7Plus(s.addr, opts))
	t.Cleanup(func() { _ = plc.Close() })
	ok(t, plc.Open())
	return plc
}

func TestS7PlusReadsAndWritesWithS7Types(t *testing.T) {
	s, _ := s7PlusSim(t)
	plc := openS7Plus(t, S7PlusOptions{})
	ctx := testCtx(t)
	r := must(plc.Read(ctx, "Line1.Conveyor.Speed", "Line1.Status", "Mode", "Line1.Nope"))
	equal(t, []any{r[0].Value, r[0].Type, r[1].Value, r[1].Type, r[2].Value}, []any{1.5, "REAL", int64(4660), "WORD", int64(3)})
	equal(t, r[3].Error.Kind, KindNotFound)
	ok(t, must(plc.WriteTag(ctx, "Line1.Label", "Batch7")).Err())
	equal(t, must(plc.ReadTag(ctx, "Line1.Label")).Value, "Batch7")
	w := must(plc.Write(ctx, WriteItem{"Line1.Count", 42}, WriteItem{"Line1.Count", "x"}))
	ok(t, w[0].Err())
	equal(t, w[1].Error.Kind, KindBadValue)
	equal(t, s.command(t, `{"cmd": "value", "path": "Line1.Count"}`), 42.0)
}

func TestS7PlusReadsPastThePLCLimitAreSplit(t *testing.T) {
	s, _ := s7PlusSim(t)
	plc := openS7Plus(t, S7PlusOptions{SessionOptions: SessionOptions{KeepAlive: Forever}})
	names := make([]string, 250)
	for i := range names {
		names[i] = fmt.Sprintf("Line1.Items[%d]", i+1)
	}
	before := s.requests(t)
	r := must(plc.Read(testCtx(t), names...))
	equal(t, len(r), 250)
	for _, tag := range r {
		ok(t, tag.Err())
	}
	equal(t, s.requests(t)-before, int64(3))
}

func TestS7PlusBrowseAndCPUInfo(t *testing.T) {
	plc := openS7Plus(t, S7PlusOptions{})
	tags := must(plc.Tags())
	line1 := tags["Line1"].(Object)
	equal(t, []any{line1["kind"], line1["description"]}, []any{"data_block", "Main line"})
	equal(t, tags["StartButton"].(Object)["type"], "BOOL")
	if _, found := must(plc.DataTypes())["Recipe"]; !found {
		t.Fatal("no Recipe type")
	}
	found := false
	for _, s := range must(plc.TagList()) {
		found = found || s["name"] == "Line1.Conveyor.Speed"
		for k, v := range s {
			if _, isFloat := v.(float64); isFloat {
				t.Fatalf("%s %s is a float64, not an integer: %v", s["name"], k, v)
			}
		}
	}
	if !found {
		t.Fatal("Line1.Conveyor.Speed not in the tag list")
	}
	info := must(plc.TagInfo("Line1.Hidden"))
	equal(t, []any{info["type"], info["hmi_accessible"]}, []any{"INT", false})
	_, err := plc.TagInfo("Line1.Nope")
	wantStatus(t, err, StatusRequest)

	cpu := must(plc.PLCInfo())
	equal(t, []any{cpu["name"], cpu["max_read"]}, []any{"PLC_Line1", 100.0})
	equal(t, must(plc.PLCName()), "PLC_Line1")
	equal(t, must(plc.TagsVersion()), uint64(1))
	equal(t, must(plc.RefreshTags()), false)
	equal(t, must(plc.TagsVersion()), uint64(1))
	equal(t, must(plc.SocketTimeout()), 10*time.Second)
}

func TestS7PlusFingerprintIsExposedAndCanBePinned(t *testing.T) {
	s, fingerprint := s7PlusSim(t)
	plc := must(NewS7Plus(s.addr, S7PlusOptions{}))
	defer plc.Close()
	equal(t, must(plc.Fingerprint()), "")
	ok(t, plc.Open())
	equal(t, must(plc.Fingerprint()), fingerprint)
	equal(t, must(plc.Info())["fingerprint"], fingerprint)

	pinned := openS7Plus(t, S7PlusOptions{TLSFingerprint: strings.ToLower(strings.ReplaceAll(fingerprint, ":", ""))})
	equal(t, pinned.Connected(), true)

	wrong := must(NewS7Plus(s.addr, S7PlusOptions{TLSFingerprint: strings.Repeat("0", 64)}))
	defer wrong.Close()
	wantStatus(t, wrong.Open(), StatusComm)
	equal(t, must(wrong.Fingerprint()), fingerprint)
	_, err := NewS7Plus(s.addr, S7PlusOptions{TLSFingerprint: "zz"})
	wantStatus(t, err, StatusRequest)
}

func TestS7PlusSessionsSubscriptionsAndReconnect(t *testing.T) {
	s, _ := s7PlusSim(t)
	plc := must(NewS7Plus(s.addr, S7PlusOptions{SessionOptions: SessionOptions{ReconnectMin: 50 * time.Millisecond}}))
	defer plc.Close()
	events := must(plc.ConnectionEvents())
	ok(t, plc.Open())
	equal(t, receive(t, events, "connected").Kind, EventConnected)
	ctx := testCtx(t)
	read, write := goRead(ctx, plc.Driver, "Line1.Status"), goWrite(ctx, plc.Driver, WriteItem{"Line1.Count", 5})
	equal(t, receive(t, read, "the read").tags[0].Value, int64(4660))
	ok(t, receive(t, write, "the write").tags[0].Err())

	sub := must(plc.Subscribe([]string{"Line1.Count"}, SubscribeOptions{Interval: 50 * time.Millisecond}))
	equal(t, receive(t, sub.C, "the first value").Tags[0].Value, int64(5))
	must(plc.WriteTag(ctx, "Line1.Count", 6))
	equal(t, receive(t, sub.C, "the change").Tags[0].Value, int64(6))
	ok(t, sub.Close())

	s.command(t, `{"cmd": "fault", "fault": {"close_connections": true}}`)
	_, _ = plc.Read(ctx, "Line1.Count")
	equal(t, receive(t, events, "disconnected").Kind, EventDisconnected)
	equal(t, receive(t, events, "reconnecting").Kind, EventReconnecting)
	for e := receive(t, events, "connected"); e.Kind != EventConnected; e = receive(t, events, "connected") {
		equal(t, e.Kind, EventReconnecting)
	}
	equal(t, must(plc.ReadTag(ctx, "Line1.Count")).Value, int64(6))
}

// ---------------------------------------------------------------------------------------------------- OPC UA

func opcuaSim(t testing.TB) (s *sim, url string, node func(string) string) {
	s = startSim(t, "example_opcua.json", 2)
	url = strings.TrimPrefix(s.lines[0], "endpoint ")
	ns := strings.TrimPrefix(s.lines[1], "namespace ")
	return s, url, func(name string) string { return "ns=" + ns + ";s=" + name }
}

func TestOPCUAReadsWritesAndBrowses(t *testing.T) {
	s, url, node := opcuaSim(t)
	ua := must(NewOPCUA(url, OPCUAOptions{Timeout: 5 * time.Second}))
	defer ua.Close()
	ok(t, ua.Open())
	ctx := testCtx(t)
	r := must(ua.Read(ctx, node("Line1.Speed"), node("Line1.Stamp"), node("No.Such"), "bad id"))
	if _, isFloat := r[0].Value.(float64); !isFloat || r[0].Type != "Double" {
		t.Fatalf("Line1.Speed %v", r[0])
	}
	if !strings.HasPrefix(r[1].Value.(string), "2026-11-18T16:34:46") || r[1].Type != "DateTime" {
		t.Fatalf("Line1.Stamp %v", r[1])
	}
	equal(t, []any{r[2].Error.Kind, r[3].Error.Kind}, []any{KindNotFound, KindBadRequest})

	ok(t, must(ua.WriteTag(ctx, node("Line1.Name"), "Mix9")).Err())
	equal(t, must(ua.ReadTag(ctx, node("Line1.Name"))).Value, "Mix9")
	w := must(ua.Write(ctx, WriteItem{node("Line1.Count"), 41}, WriteItem{node("Line1.Locked"), 1}))
	ok(t, w[0].Err())
	equal(t, w[1].Error.Kind, KindAccess)
	equal(t, s.command(t, `{"cmd": "value", "name": "Line1.Count"}`), 41.0)

	var speed *BrowseNode
	for _, n := range must(ua.Browse(node("Line1"))) {
		if n.BrowseName == "Speed" {
			n := n
			speed = &n
		}
	}
	if speed == nil || speed.NodeID != node("Line1.Speed") || speed.DataType != "Double" {
		t.Fatalf("Speed %+v", speed)
	}
	found := false
	for _, n := range must(ua.Browse("")) {
		found = found || n.NodeID == node("Line1")
	}
	if !found {
		t.Fatal("Line1 not under Objects")
	}
	_, err := NewOPCUA("192.0.2.1:4840", OPCUAOptions{})
	wantStatus(t, err, StatusRequest)
}

func TestOPCUAIdentitiesAndAnEncryptedChannel(t *testing.T) {
	_, url, node := opcuaSim(t)
	ua := must(NewOPCUA(url, OPCUAOptions{SecurityPolicy: "Basic256Sha256", SecurityMode: "SignAndEncrypt",
		Username: "operator", Password: "secret", TrustServerCerts: true}))
	defer ua.Close()
	ok(t, ua.Open())
	equal(t, must(ua.ReadTag(testCtx(t), node("Line1.Running"))).Value, true)
	wrong := must(NewOPCUA(url, OPCUAOptions{Username: "operator", Password: "nope", SessionOptions: SessionOptions{NoReconnect: true}}))
	defer wrong.Close()
	wantStatus(t, wrong.Open(), StatusComm)
}

func TestOPCUASessionsAndSubscriptions(t *testing.T) {
	s, url, node := opcuaSim(t)
	ua := must(NewOPCUA(url, OPCUAOptions{}))
	defer ua.Close()
	ok(t, ua.Open())
	ctx := testCtx(t)
	recipe := node("Line1.Recipe")
	ok(t, must(ua.WriteTag(ctx, recipe, []int64{4, 5, 6})).Err())
	equal(t, must(ua.ReadTag(ctx, recipe)).Type, "Int16[3]")

	ok(t, must(ua.WriteTag(ctx, node("Line1.Speed"), 2.5)).Err())
	sub := must(ua.Subscribe([]string{node("Line1.Speed")}, SubscribeOptions{Interval: 50 * time.Millisecond}))
	defer sub.Close()
	equal(t, receive(t, sub.C, "the first value").Tags[0].Value, 2.5)
	s.command(t, `{"cmd": "set", "name": "Line1.Speed", "value": 3.5}`)
	equal(t, receive(t, sub.C, "the change").Tags[0].Value, 3.5)
	equal(t, ua.ConnectionState(), StateConnected)
	if must(ua.Stats()).Requests == 0 {
		t.Fatal("no requests counted")
	}
}

// ---------------------------------------------------------------------------------------------------- adapter

func station(t testing.TB) *Adapter {
	a := must(StartAdapter(AdapterConfig{
		Inputs:        map[uint32]int{100: 8},
		Outputs:       map[uint32]int{150: 4},
		Configs:       map[uint32]int{199: 0},
		ProductName:   "Station",
		ProductCode:   7,
		RevisionMajor: 2, RevisionMinor: 3,
		AppName: "Station",
		Bind:    "127.0.0.1",
		Port:    AnyPort,
		IOPort:  AnyPort,
	}))
	t.Cleanup(func() { _ = a.Close() })
	return a
}

func TestAdapterServesItsAssemblies(t *testing.T) {
	a := station(t)
	ok(t, a.SetInput(100, []byte{1, 2}))
	equal(t, must(a.Input(100)), []byte{1, 2, 0, 0, 0, 0, 0, 0})
	data, run, err := a.Output(150)
	ok(t, err)
	equal(t, []any{data, run}, []any{[]byte{0, 0, 0, 0}, false}) // nothing from a controller yet
	equal(t, must(a.Config(199)), []byte{})
	if e := must(a.NextEvent(50 * time.Millisecond)); e != nil {
		t.Fatalf("event %+v", e)
	}
	equal(t, len(must(a.Connections())), 0)
	equal(t, must(a.Stats()).Produced, int64(0))
	wantStatus(t, a.SetInput(101, nil), StatusRequest)
}

func TestAdapterBeyondMaxSessionsDisconnects(t *testing.T) {
	a := must(StartAdapter(AdapterConfig{Inputs: map[uint32]int{100: 8}, Bind: "127.0.0.1", Port: AnyPort, IOPort: AnyPort,
		MaxSessions: NoSessions, IdleTimeout: Forever}))
	defer a.Close()
	browser := must(NewCIP(a.Address, CIPOptions{}))
	defer browser.Close()
	wantStatus(t, browser.Open(), StatusComm)
}

func TestBrowsersReadTheAdapterIdentityAndApp(t *testing.T) {
	a := station(t)
	ok(t, a.SetDetail("station 2"))
	browser := must(NewCIP(a.Address, CIPOptions{}))
	defer browser.Close()
	ok(t, browser.Open())
	id := must(browser.GetIdentity(""))
	equal(t, []any{id["product_name"], id["revision"].(Object)["major"]}, []any{"Station", 2.0})
	equal(t, must(browser.GetApp(""))["summary"], "Station · station 2 · no connection")
}

func TestAdapterStopWakesAWaitingGoroutine(t *testing.T) {
	a := station(t)
	waiting := make(chan *AdapterEvent, 1)
	var wg sync.WaitGroup
	wg.Add(1)
	go func() {
		defer wg.Done()
		e, _ := a.NextEvent(Forever)
		waiting <- e
	}()
	ok(t, a.Stop())
	if e := receive(t, waiting, "NextEvent to return"); e != nil {
		t.Fatalf("event %+v", e)
	}
	wg.Wait()
	_, err := a.Input(100)
	wantStatus(t, err, StatusInvalidArgument)
	ok(t, a.Stop()) // twice is fine
	ok(t, a.Close())
	_, err = a.Input(100)
	wantStatus(t, err, StatusInvalidArgument)
}

func TestAdapterBadConfigIsRefused(t *testing.T) {
	_, err := StartAdapter(AdapterConfig{Inputs: map[uint32]int{100: 8}, Outputs: map[uint32]int{100: 4}, Port: AnyPort, IOPort: AnyPort})
	wantStatus(t, err, StatusRequest)
}

// ---------------------------------------------------------------------------------------------------- trends

func TestTrendSamplesTypedValuesUntilStopped(t *testing.T) {
	plc := openLogix(t, LogixOptions{})
	tags := []string{"sint1", "udint1", "timer1.ACC", "timer1.TT", "dint_ary[2]", "bool_ary[5]"}
	trend := must(plc.Trend(tags, TrendOptions{Period: 5 * time.Millisecond}))
	defer trend.Close()
	info := must(trend.Info())
	equal(t, info.Pens[3], TrendPen{"timer1.TT", "BOOL"})
	equal(t, info.Running, true)
	var samples []TrendSample
	eventually(t, "two samples", func() bool {
		samples = append(samples, must(trend.Read())...)
		return len(samples) >= 2
	})
	reads := must(plc.Read(testCtx(t), tags...))
	for i, r := range reads {
		equal(t, samples[0].Values[i], r.Value)
	}
	equal(t, samples[0].Time, info.StartTime.Add(samples[0].Elapsed))
	if gap := samples[1].Elapsed - samples[0].Elapsed; gap < 5*time.Millisecond-128*time.Microsecond || gap > 5*time.Millisecond+128*time.Microsecond {
		t.Fatalf("sample gap %v", gap)
	}
	ok(t, trend.Stop())
	info = must(trend.Info())
	equal(t, []any{info.Running, info.Error}, []any{false, ""})
}

func TestTrendWithADurationStopsByItself(t *testing.T) {
	plc := openLogix(t, LogixOptions{})
	trend := must(plc.Trend([]string{"dint1"}, TrendOptions{Period: 5 * time.Millisecond, Duration: 50 * time.Millisecond}))
	defer trend.Close()
	eventually(t, "the trend to stop", func() bool { return !must(trend.Info()).Running })
	equal(t, int64(len(must(trend.Read()))), must(trend.Info()).Received)
}

func TestUntrendableTagsAreRequestErrors(t *testing.T) {
	plc := openLogix(t, LogixOptions{})
	_, err := plc.Trend([]string{"lreal1"}, TrendOptions{})
	wantStatus(t, err, StatusRequest)
	_, err = plc.Trend([]string{"str1"}, TrendOptions{})
	if !errors.Is(err, StatusRequest) {
		t.Fatalf("str1: %v", err)
	}
}
