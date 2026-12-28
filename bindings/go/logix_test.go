package ciplink

import (
	"bytes"
	"encoding/hex"
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"
)

func logixSim(t testing.TB) *sim { return startSim(t, "example_controller.json", 0) }
func slcSim(t testing.TB) *sim   { return startSim(t, "example_slc.json", 0) }

func openLogix(t testing.TB, opts LogixOptions) *LogixDriver {
	t.Helper()
	plc := must(NewLogix(logixSim(t).addr, opts))
	t.Cleanup(func() { _ = plc.Close() })
	ok(t, plc.Open())
	return plc
}

func TestOpenConnectsAndDisconnectCloses(t *testing.T) {
	plc := must(NewLogix(logixSim(t).addr, LogixOptions{}))
	defer plc.Close()
	equal(t, plc.Connected(), false)
	ok(t, plc.Open())
	equal(t, plc.Connected(), true)
	ok(t, plc.Disconnect())
	equal(t, plc.Connected(), false)
	ok(t, plc.Open())
	equal(t, plc.Connected(), true)
	ok(t, plc.Close())
	equal(t, plc.Connected(), false)
	_, err := plc.Read(testCtx(t), "dint1")
	wantStatus(t, err, StatusInvalidArgument)
	ok(t, plc.Close()) // twice is fine
	if Version() == "" {
		t.Fatal("no library version")
	}
}

func TestReadAtomicTagsReturnsTypedValues(t *testing.T) {
	logixSim(t).command(t, `{"cmd": "set", "path": "dint1", "value": 2147483647}`)
	plc := openLogix(t, LogixOptions{})
	r := must(plc.Read(testCtx(t), "dint1", "sint1", "lint1", "ulint1", "real1", "lreal1"))
	for _, tag := range r {
		ok(t, tag.Err())
	}
	equal(t, r[0], Tag{Name: "dint1", Value: int64(2147483647), Type: "DINT"})
	if _, isInt := r[1].Value.(int64); !isInt {
		t.Fatalf("sint1 %T", r[1].Value)
	}
	equal(t, r[3].Type, "ULINT")
	if _, isFloat := r[4].Value.(float64); !isFloat {
		t.Fatalf("real1 %T", r[4].Value)
	}
}

func TestWriteAtomicThenReadBack(t *testing.T) {
	plc := openLogix(t, LogixOptions{})
	ctx := testCtx(t)
	for _, w := range []WriteItem{{"dint1", 1234}, {"real1", 0.5}, {"lint1", int64(-9000000000)}, {"lreal1", 2.0}} {
		ok(t, must(plc.WriteTag(ctx, w.Tag, w.Value)).Err())
	}
	r := must(plc.Read(ctx, "dint1", "real1", "lint1", "lreal1"))
	equal(t, []any{r[0].Value, r[1].Value, r[2].Value, r[3].Value}, []any{int64(1234), 0.5, int64(-9000000000), 2.0})
	batch := must(plc.Write(ctx, WriteItem{"dint1", 7}, WriteItem{"int1", int16(-1234)}))
	equal(t, []string{batch[0].Name, batch[1].Name}, []string{"dint1", "int1"})
	ok(t, batch[1].Err())
}

func TestArraysStructsStringsAndBits(t *testing.T) {
	plc := openLogix(t, LogixOptions{})
	ctx := testCtx(t)
	equal(t, len(must(plc.ReadTag(ctx, "dint_ary[1]{3}")).Value.([]any)), 3)
	ok(t, must(plc.WriteTag(ctx, "dint_ary[0]{2}", []int{7, 8})).Err())
	equal(t, must(plc.ReadTag(ctx, "dint_ary[0]{2}")).Value, []any{int64(7), int64(8)})

	udt := must(plc.ReadTag(ctx, "udt1"))
	equal(t, udt.Type, "AtomicUDT")
	var names []string
	for _, m := range udt.Value.(Struct) {
		names = append(names, m.Name)
	}
	equal(t, names, []string{"bool", "sint", "int", "dint", "lint", "real"})
	w := map[string]any{"bool": false, "sint": 1, "int": 2, "dint": 3, "lint": 4, "real": 0.25}
	ok(t, must(plc.WriteTag(ctx, "udt1", w)).Err())
	equal(t, must(plc.ReadTag(ctx, "udt1.real")).Value, 0.25)
	equal(t, must(plc.ReadTag(ctx, "timer1.PRE")).Value, int64(5000))

	equal(t, must(plc.ReadTag(ctx, "str1")).Value, "Hello Logix")
	ok(t, must(plc.WriteTag(ctx, "str20", "hi there")).Err())
	equal(t, must(plc.ReadTag(ctx, "str20")).Value, "hi there")
	tooLong := must(plc.WriteTag(ctx, "str20", strings.Repeat("x", 30)))
	if !errors.Is(tooLong.Err(), KindBadValue) {
		t.Fatalf("too long: %v", tooLong)
	}

	ok(t, must(plc.WriteTag(ctx, "dint_ary[5].3", true)).Err())
	equal(t, must(plc.ReadTag(ctx, "dint_ary[5].3")).Value, true)
	ok(t, must(plc.WriteTag(ctx, "dint_ary[5].3", false)).Err())
	equal(t, must(plc.ReadTag(ctx, "dint_ary[5].3")).Value, false)
}

func TestPerTagErrorsAreDataWithAKind(t *testing.T) {
	plc := openLogix(t, LogixOptions{})
	r := must(plc.Read(testCtx(t), "no_such_tag", "int1"))
	if r[0].OK() || r[0].Value != nil || r[0].Error.Message == "" {
		t.Fatalf("missing tag: %v", r[0])
	}
	if !errors.Is(r[0].Err(), KindNotFound) || errors.Is(r[0].Err(), KindBadValue) {
		t.Fatalf("kind: %v", r[0].Error.Kind)
	}
	var te *TagError
	if !errors.As(r[0].Err(), &te) || te.Kind != KindNotFound {
		t.Fatal("errors.As *TagError")
	}
	ok(t, r[1].Err())
	w := must(plc.WriteTag(testCtx(t), "sint1", 1000))
	equal(t, w.Error.Kind, KindBadValue)
}

func TestWholeCallFailuresAreStatusErrors(t *testing.T) {
	_, err := NewLogix("127.0.0.1", LogixOptions{ConnectionSize: -5})
	wantStatus(t, err, StatusInvalidArgument)
	if !errors.Is(err, StatusInvalidArgument) || errors.Is(err, StatusComm) {
		t.Fatal("errors.Is on the status")
	}

	refused := must(NewLogix("127.0.0.1:1", LogixOptions{SessionOptions: SessionOptions{SocketTimeout: time.Second}}))
	defer refused.Close()
	err = refused.Open()
	if e := wantStatus(t, err, StatusComm); e.Message == "" {
		t.Fatal("no message")
	}

	plc := must(NewLogix(logixSim(t).addr, LogixOptions{}))
	defer plc.Close()
	_, err = plc.WriteTag(testCtx(t), "dint1", struct{}{})
	wantStatus(t, err, StatusInvalidArgument)
}

func TestTagsTagListInfoAndDataTypes(t *testing.T) {
	plc := openLogix(t, LogixOptions{})
	tags := must(plc.Tags())
	equal(t, tags["dint1"].(Object)["data_type"], "DINT")
	if len(must(plc.TagList("", true, ""))) == 0 {
		t.Fatal("empty tag list")
	}
	equal(t, must(plc.Info())["product_name"], "1756-SIM/A")
	equal(t, must(plc.TagInfo("udt1.dint"))["data_type"], "DINT")
	if _, found := must(plc.DataTypes())["AtomicUDT"]; !found {
		t.Fatal("no AtomicUDT")
	}
}

func TestTagListTakesProgramCacheAndFilter(t *testing.T) {
	plc := openLogix(t, LogixOptions{})
	program := must(plc.TagList("MainProgram", false, ""))
	for _, tag := range program {
		if !strings.HasPrefix(tag["tag_name"].(string), "Program:MainProgram.") {
			t.Fatalf("program tag %v", tag["tag_name"])
		}
	}
	if _, found := must(plc.Tags())["dint1"]; !found {
		t.Fatal("cache replaced without cache")
	}
	filtered := must(plc.TagList("", false, "dint"))
	if len(filtered) == 0 {
		t.Fatal("no filtered tags")
	}
	for _, tag := range filtered {
		if !strings.HasPrefix(tag["tag_name"].(string), "dint") {
			t.Fatalf("filtered tag %v", tag["tag_name"])
		}
	}
	must(plc.TagList("MainProgram", true, ""))
	for name := range must(plc.Tags()) {
		if !strings.HasPrefix(name, "Program:MainProgram.") {
			t.Fatalf("cached tag %v", name)
		}
	}
}

func TestPLCTimeRoundTrips(t *testing.T) {
	plc := openLogix(t, LogixOptions{})
	when := time.Date(2023, 11, 14, 22, 13, 20, 0, time.UTC)
	ok(t, plc.SetPLCTime(when))
	got := must(plc.PLCTime())
	if got.Before(when) || got.Location() != time.UTC {
		t.Fatalf("PLC time %v", got)
	}
}

func TestGenericMessageAndListIdentity(t *testing.T) {
	plc := openLogix(t, LogixOptions{})
	r := must(plc.GenericMessage(Message{Service: 0x0e, Class: 1, Instance: 1, Attribute: 3, Name: "product_code"}))
	ok(t, r.Err())
	equal(t, r.Name, "product_code")
	equal(t, r.Value, []byte{0xa6, 0x00})
	equal(t, must(ListIdentity(logixSim(t).addr))["product_name"], "1756-SIM/A")
}

func TestCIPDriverHasNoSessionFeatures(t *testing.T) {
	cip := must(NewCIP(logixSim(t).addr, CIPOptions{}))
	defer cip.Close()
	ok(t, cip.Open())
	_, err := cip.Read(testCtx(t), "dint1")
	wantStatus(t, err, StatusUnsupported)
	_, err = cip.Subscribe([]string{"dint1"}, SubscribeOptions{})
	wantStatus(t, err, StatusUnsupported)
	_, err = cip.ConnectionEvents()
	wantStatus(t, err, StatusUnsupported)
	_, err = cip.Stats()
	wantStatus(t, err, StatusUnsupported)
}

func TestOneDriverServesManyGoroutines(t *testing.T) {
	plc := openLogix(t, LogixOptions{})
	ctx := testCtx(t)
	var wg sync.WaitGroup
	errs := make(chan error, 8)
	for g := 0; g < 8; g++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for i := 0; i < 20; i++ {
				tag, err := plc.ReadTag(ctx, "int1")
				if err == nil {
					err = tag.Err()
				}
				if err == nil && tag.Value != int64(-1234) {
					err = errors.New("wrong value")
				}
				if err != nil {
					errs <- err
					return
				}
			}
		}()
	}
	wg.Wait()
	close(errs)
	for err := range errs {
		t.Fatal(err)
	}
}

func TestPLCNameInfoModuleAndTagTable(t *testing.T) {
	plc := openLogix(t, LogixOptions{})
	equal(t, must(plc.PLCName()), "SimPLC")
	equal(t, must(plc.PLCInfo())["keyswitch"], "REMOTE RUN")
	equal(t, must(plc.GetModuleInfo(1))["product_name"], "1756-EN2T/D")
	equal(t, len(must(plc.TagTableVersion())), 5)
	equal(t, must(plc.CheckTagTable()), false)
	d := must(plc.TagDescriptions([]string{"dint1", "int1"}, 0x7F, ""))
	equal(t, d[0].Name, "dint1.@Description")
	equal(t, len(d), 2)
	ok(t, plc.AuthenticateMetadata(nil, nil))
}

func TestReadPlannedGivesWhatReadGives(t *testing.T) {
	plc := openLogix(t, LogixOptions{})
	tags := []string{"udt1.dint", "udt1.real"}
	plain := must(plc.Read(testCtx(t), tags...))
	for _, got := range [][]Tag{must(plc.ReadPlanned(tags)), must(plc.ReadPlanned(tags, "udt1"))} {
		equal(t, len(got), 2)
		equal(t, got[0], plain[0])
		equal(t, got[1], plain[1])
	}
	if must(plc.ReadPlanned([]string{"dint1"}, "dint1"))[0].Err() == nil {
		t.Fatal("dint1 is not a structure")
	}
}

func TestRawSendsReturnReplyFrames(t *testing.T) {
	// Get Attribute Single of the identity's product code; its reply frame ends with 8e 00 00 00 a6 00
	request := []byte{0x0e, 0x03, 0x20, 0x01, 0x24, 0x01, 0x30, 0x03}
	reply := []byte{0x8e, 0x00, 0x00, 0x00, 0xa6, 0x00}
	plc := openLogix(t, LogixOptions{})
	u := must(plc.SendUnconnected(request))
	if u[0] != 0x6f || !bytes.HasSuffix(u, reply) {
		t.Fatalf("unconnected % x", u)
	}
	c := must(plc.SendConnected(request))
	if c[0] != 0x70 || !bytes.HasSuffix(c, reply) {
		t.Fatalf("connected % x", c)
	}
	slc := must(NewSLC(slcSim(t).addr, SLCOptions{}))
	defer slc.Close()
	ok(t, slc.Open())
	equal(t, must(slc.SendUnconnected(request))[0], byte(0x6f))
	ok(t, plc.Disconnect())
	_, err := plc.SendUnconnected(request)
	wantStatus(t, err, StatusComm)
}

func TestConnectionSizeChangesOnlyWhileClosed(t *testing.T) {
	plc := must(NewLogix(logixSim(t).addr, LogixOptions{}))
	defer plc.Close()
	equal(t, must(plc.ConnectionSize()), 4000)
	ok(t, plc.SetConnectionSize(500))
	equal(t, must(plc.ConnectionSize()), 500)
	wantStatus(t, plc.SetConnectionSize(0), StatusInvalidArgument)
	wantStatus(t, plc.SetConnectionSize(65536), StatusInvalidArgument)
	ok(t, plc.Open())
	equal(t, len(must(plc.ReadTag(testCtx(t), "big_ary{2000}")).Value.([]any)), 2000)
	wantStatus(t, plc.SetConnectionSize(4000), StatusRequest)
	ok(t, plc.Disconnect())
	ok(t, plc.SetConnectionSize(4000))
}

func TestSocketTimeoutIsSetOnOpenAndClosedDrivers(t *testing.T) {
	slc := must(NewSLC(slcSim(t).addr, SLCOptions{SessionOptions: SessionOptions{SocketTimeout: 3 * time.Second}}))
	defer slc.Close()
	equal(t, must(slc.SocketTimeout()), 3*time.Second)
	ok(t, slc.SetSocketTimeout(Forever))
	equal(t, must(slc.SocketTimeout()), Forever)
	wantStatus(t, slc.SetSocketTimeout(0), StatusInvalidArgument)
	ok(t, slc.Open())
	ok(t, slc.SetSocketTimeout(2500*time.Millisecond))
	equal(t, must(slc.SocketTimeout()), 2500*time.Millisecond)
	ok(t, must(slc.ReadTag(testCtx(t), "N7:0")).Err())
}

func TestAuthenticateMetadataWithCallerCredentials(t *testing.T) {
	text := must(os.ReadFile(filepath.Join(repo, "crates", "ciplink", "tests", "fixtures", "logix_descriptions.json")))
	var fixture struct {
		Credentials struct{ Certificate, Key string }
	}
	ok(t, json.Unmarshal(text, &fixture))
	cert := must(hex.DecodeString(fixture.Credentials.Certificate))
	key := must(hex.DecodeString(fixture.Credentials.Key))
	plc := openLogix(t, LogixOptions{})
	ok(t, plc.AuthenticateMetadata(cert, key))
	ok(t, plc.AuthenticateMetadata(nil, nil))
	wantStatus(t, plc.AuthenticateMetadata(cert, key[:10]), StatusRequest)
	wantStatus(t, plc.AuthenticateMetadata([]byte{}, []byte{}), StatusRequest)
}

func TestSLCReadsWritesAndFiles(t *testing.T) {
	slc := must(NewSLC(slcSim(t).addr, SLCOptions{}))
	defer slc.Close()
	ok(t, slc.Open())
	ctx := testCtx(t)
	ok(t, must(slc.WriteTag(ctx, "N7:1", 42)).Err())
	equal(t, must(slc.ReadTag(ctx, "N7:1")).Value, int64(42))
	equal(t, len(must(slc.ReadTag(ctx, "N7:0{2}")).Value.([]any)), 2)
	if must(slc.ReadTag(ctx, "N99:0")).OK() {
		t.Fatal("N99:0 read")
	}
	equal(t, must(slc.ProcessorType()), "1747-L552")
	if must(slc.FileDirectory())["N7"].Elements <= 0 {
		t.Fatal("no N7 elements")
	}
	equal(t, len(must(slc.DatalogQueue(2, 1))), 2)
	if must(slc.GetModuleInfo(0)) == nil {
		t.Fatal("no module info")
	}
}

func TestBrowsingListsPortsSlotsAndDevices(t *testing.T) {
	cip := must(NewCIP(logixSim(t).addr, CIPOptions{}))
	defer cip.Close()
	ok(t, cip.Open())
	equal(t, must(cip.GetIdentity(""))["product_name"], "1756-SIM/A")
	equal(t, must(cip.GetIdentity("bp/1"))["product_name"], "1756-EN2T/D")
	if must(cip.GetApp("")) != nil {
		t.Fatal("a controller is no ciplink device")
	}
	ports := must(cip.GetPorts(""))
	equal(t, ports[0]["type_name"], "Backplane")
	equal(t, len(ports[0]["nodes"].([]any)), 10)
	equal(t, ports[1]["ip"], "192.168.1.10")

	slots := must(cip.BrowsePort("", 1, []string{"1", "2", "3"}, 2))
	equal(t, slots[0]["route"], "1/1")
	equal(t, slots[1]["identity"].(Object)["product_name"], "1756-IB16/A")
	if slots[2]["identity"] != nil || slots[2]["error"] == nil {
		t.Fatalf("slot 3 %v", slots[2])
	}
	var found []any
	for _, n := range must(cip.BrowsePort("", 2, nil, 0)) {
		if n["identity"] != nil {
			found = append(found, n["route"])
		}
	}
	equal(t, found, []any{"2/192.168.1.20"})
}

func TestScanCallsBackUntilToldToStop(t *testing.T) {
	plc := openLogix(t, LogixOptions{})
	seen, first := 0, ""
	ok(t, plc.ScanPort("", 2, nil, 4, func(node Object) bool {
		seen++
		if id, isObj := node["identity"].(Object); isObj {
			first = id["product_name"].(string)
		}
		return first == ""
	}))
	equal(t, first, "1734-AENTR/C")
	if seen >= 254 {
		t.Fatal("the scan did not stop")
	}
	defer func() {
		if p := recover(); p != "stop" {
			t.Fatalf("panic %v", p)
		}
	}()
	_ = plc.ScanPort("", 1, nil, 0, func(Object) bool { panic("stop") })
}
