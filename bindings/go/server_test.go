package ciplink

import (
	"io"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestTagServerServesUntilClosed(t *testing.T) {
	dir := t.TempDir()
	ok(t, os.WriteFile(filepath.Join(dir, "tags.json"), []byte(`{"Speed": "REAL"}`), 0o644))
	config := filepath.Join(dir, "tagserver.toml")
	ok(t, os.WriteFile(config, []byte("[server]\naudit_log = \"\"\npages_file = \"\"\n"+
		"[plc.P]\npath = \"192.0.2.1\"\nmock_tags = \"tags.json\"\n[token.t]\nsecret = \"s\"\n"), 0o644))
	server := must(StartTagServer(config, TagServerOptions{Mock: true, Port: AnyPort}))
	if !strings.HasPrefix(server.Address, "127.0.0.1:") {
		t.Fatalf("address %q", server.Address)
	}
	// 503, with the same body, until the PLC is connected
	eventually(t, "the mock PLC to connect", func() bool {
		resp, err := http.Get("http://" + server.Address + "/health")
		if err != nil {
			return false
		}
		defer resp.Body.Close()
		body, _ := io.ReadAll(resp.Body)
		return strings.Contains(string(body), `"P":{"state":"connected"`)
	})
	ok(t, server.Close())
	ok(t, server.Close()) // twice is fine
}

func TestTagServerReportsABadConfig(t *testing.T) {
	_, err := StartTagServer("no/such/tagserver.toml", TagServerOptions{})
	wantStatus(t, err, StatusInvalidArgument)
}
