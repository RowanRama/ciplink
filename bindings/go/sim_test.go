package ciplink

import (
	"bufio"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"runtime"
	"strings"
	"sync"
	"testing"
	"time"
)

// long bounds every wait of the tests.
const long = 10 * time.Second

// repo is the repository root (bindings/go/../..).
var repo, _ = filepath.Abs(filepath.Join("..", ".."))

// sim is a ciplink-sim process (crates/ciplink-sim) serving one config on a free port, as the C# tests run it.
type sim struct {
	cmd   *exec.Cmd
	in    io.WriteCloser
	out   *bufio.Reader
	mu    sync.Mutex
	addr  string   // "127.0.0.1:PORT"
	lines []string // the lines it printed after "listening on"
}

var (
	simOnce  sync.Once
	simExe   string
	simErr   error
	simsMu   sync.Mutex
	sims     = map[string]*sim{}
	simsList []*sim
)

// startSim runs tools/sim/<config> (built once with cargo), reading extra header lines after "listening on".
// The simulators run for the whole test binary; TestMain stops them.
func startSim(t testing.TB, config string, extra int, args ...string) *sim {
	t.Helper()
	simOnce.Do(func() {
		build := exec.Command("cargo", "build", "-p", "ciplink-sim")
		build.Dir, build.Stdout, build.Stderr = repo, os.Stderr, os.Stderr
		simErr = build.Run()
		simExe = filepath.Join(repo, "target", "debug", "ciplink-sim")
		if runtime.GOOS == "windows" {
			simExe += ".exe"
		}
	})
	if simErr != nil {
		t.Fatalf("cargo build -p ciplink-sim: %v", simErr)
	}
	key := config + strings.Join(args, " ")
	simsMu.Lock()
	defer simsMu.Unlock()
	if s := sims[key]; s != nil {
		return s
	}
	cmdArgs := append([]string{"--config", filepath.Join(repo, "tools", "sim", config), "--port", "0", "--exit-on-eof"}, args...)
	cmd := exec.Command(simExe, cmdArgs...)
	cmd.Stderr = os.Stderr
	in, err := cmd.StdinPipe()
	if err != nil {
		t.Fatal(err)
	}
	stdout, err := cmd.StdoutPipe()
	if err != nil {
		t.Fatal(err)
	}
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	s := &sim{cmd: cmd, in: in, out: bufio.NewReader(stdout)}
	line, _ := s.out.ReadString('\n')
	m := regexp.MustCompile(`listening on (\S+)`).FindStringSubmatch(line)
	if m == nil {
		t.Fatalf("simulator %s did not start: %q", config, line)
	}
	s.addr = m[1]
	for i := 0; i < extra; i++ {
		l, _ := s.out.ReadString('\n')
		s.lines = append(s.lines, strings.TrimSpace(l))
	}
	sims[key] = s
	simsList = append(simsList, s)
	return s
}

// command sends one command on the simulator's standard input and returns its "ok" result.
func (s *sim) command(t testing.TB, format string, args ...any) any {
	t.Helper()
	s.mu.Lock()
	defer s.mu.Unlock()
	cmd := fmt.Sprintf(format, args...)
	if _, err := io.WriteString(s.in, cmd+"\n"); err != nil {
		t.Fatal(err)
	}
	line, err := s.out.ReadString('\n')
	if err != nil {
		t.Fatalf("simulator exited: %v", err)
	}
	var answer map[string]any
	if err := json.Unmarshal([]byte(line), &answer); err != nil {
		t.Fatal(err)
	}
	if e, ok := answer["error"]; ok {
		t.Fatalf("simulator %s: %v", cmd, e)
	}
	return answer["ok"]
}

// requests is the number of requests the simulator has received.
func (s *sim) requests(t testing.TB) int64 {
	return int64(s.command(t, `{"cmd": "requests"}`).(float64))
}

// withFault runs body with a simulator fault set, then clears the faults.
func (s *sim) withFault(t testing.TB, fault string, body func()) {
	t.Helper()
	s.command(t, `{"cmd": "fault", "fault": %s}`, fault)
	defer s.command(t, `{"cmd": "clear_faults"}`)
	body()
}

func TestMain(m *testing.M) {
	code := m.Run()
	for _, s := range simsList {
		_ = s.in.Close() // --exit-on-eof
		_ = s.cmd.Process.Kill()
		_ = s.cmd.Wait()
	}
	os.Exit(code)
}

// eventually polls cond until it holds, failing the test after long.
func eventually(t testing.TB, what string, cond func() bool) {
	t.Helper()
	end := time.Now().Add(long)
	for !cond() {
		if time.Now().After(end) {
			t.Fatalf("timed out waiting for %s", what)
		}
		time.Sleep(10 * time.Millisecond)
	}
}

// ctx is a context bounded by long.
func testCtx(t testing.TB) context.Context {
	ctx, cancel := context.WithTimeout(context.Background(), long)
	t.Cleanup(cancel)
	return ctx
}

// must is v, panicking on an unexpected error (which fails the running test).
func must[T any](v T, err error) T {
	if err != nil {
		panic(fmt.Sprintf("unexpected error: %v", err))
	}
	return v
}

func ok(t testing.TB, err error) {
	t.Helper()
	if err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
}

// wantStatus checks that err is an *Error of status s.
func wantStatus(t testing.TB, err error, s Status) *Error {
	t.Helper()
	e, isErr := err.(*Error)
	if !isErr || e.Status != s {
		t.Fatalf("want a %v error, got %#v (%v)", s, err, err)
	}
	return e
}

func equal(t testing.TB, got, want any) {
	t.Helper()
	if fmt.Sprintf("%#v", got) != fmt.Sprintf("%#v", want) {
		t.Fatalf("got %#v, want %#v", got, want)
	}
}

// receive takes one item from ch within long.
func receive[T any](t testing.TB, ch <-chan T, what string) T {
	t.Helper()
	select {
	case v, open := <-ch:
		if !open {
			t.Fatalf("channel closed waiting for %s", what)
		}
		return v
	case <-time.After(long):
		t.Fatalf("timed out waiting for %s", what)
	}
	panic("unreachable")
}
