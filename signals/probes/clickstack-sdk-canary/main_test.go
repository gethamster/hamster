package main

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"
)

const secret = "private-probe-key-never-print"

func valid(t *testing.T) options {
	t.Helper()
	path := filepath.Join(t.TempDir(), "key")
	if err := os.WriteFile(path, []byte(secret+"\n"), 0600); err != nil {
		t.Fatal(err)
	}
	now := time.Now().UTC().Truncate(time.Second)
	return options{Live: true, Endpoint: "http://127.0.0.1/api/mcp", KeyFile: path, Source: strings.Repeat("a", 24), Tenant: "tenant-a", Project: "project-a", Observation: strings.Repeat("b", 32), Start: now.Add(-time.Hour).Format(time.RFC3339), End: now.Format(time.RFC3339), Timeout: 5 * time.Second}
}

func TestInputDenied(t *testing.T) {
	for name, change := range map[string]func(*options){
		"opt-in": func(o *options) { o.Live = false }, "remote-http": func(o *options) { o.Endpoint = "http://example.com/api/mcp" },
		"scheme": func(o *options) { o.Endpoint = "file:///api/mcp" }, "userinfo": func(o *options) { o.Endpoint = "https://key@example.com/api/mcp" },
		"path": func(o *options) { o.Endpoint = "https://example.com/mcp" }, "query": func(o *options) { o.Endpoint = "https://example.com/api/mcp?key=secret" },
		"fragment": func(o *options) { o.Endpoint = "https://example.com/api/mcp#secret" }, "source": func(o *options) { o.Source = "unknown" },
		"tenant": func(o *options) { o.Tenant = "a\" OR *" }, "project": func(o *options) { o.Project = "" }, "id": func(o *options) { o.Observation = "unknown'" },
		"time": func(o *options) { o.Start = "yesterday" }, "order": func(o *options) { o.Start = o.End },
		"window":  func(o *options) { o.Start = time.Now().Add(-48 * time.Hour).UTC().Format(time.RFC3339) },
		"future":  func(o *options) { o.End = time.Now().Add(time.Hour).UTC().Format(time.RFC3339) },
		"timeout": func(o *options) { o.Timeout = 0 },
	} {
		t.Run(name, func(t *testing.T) {
			o := valid(t)
			change(&o)
			if validate(o) == nil {
				t.Fatal("accepted invalid input")
			}
		})
	}
	for _, endpoint := range []string{"https://private.example/api/mcp", "http://localhost/api/mcp", "http://[::1]/api/mcp"} {
		o := valid(t)
		o.Endpoint = endpoint
		if err := validate(o); err != nil {
			t.Fatal(err)
		}
	}
}

func TestPrivateKey(t *testing.T) {
	o := valid(t)
	if k, e := readKey(o.KeyFile); e != nil || k != secret {
		t.Fatal("valid key failed")
	}
	for name, value := range map[string]string{"empty": "", "oversize": strings.Repeat("x", 4097), "header": "key\r\nAuthorization:bad", "json": "{\"key\":\"secret\"}"} {
		t.Run(name, func(t *testing.T) {
			p := filepath.Join(t.TempDir(), "key")
			os.WriteFile(p, []byte(value), 0600)
			if _, e := readKey(p); e == nil {
				t.Fatal("accepted invalid key")
			}
		})
	}
	os.Chmod(o.KeyFile, 0644)
	if _, e := readKey(o.KeyFile); e == nil {
		t.Fatal("public key accepted")
	}
	if _, e := readKey(t.TempDir()); e == nil {
		t.Fatal("directory accepted")
	}
	if _, e := readKey(filepath.Join(t.TempDir(), "absent")); e == nil {
		t.Fatal("missing accepted")
	}
	p := filepath.Join(t.TempDir(), "link")
	os.Symlink(o.KeyFile, p)
	if _, e := readKey(p); e == nil {
		t.Fatal("symlink accepted")
	}
}

type mock struct {
	mu      sync.Mutex
	methods []string
	bad     string
	query   map[string]any
	closed  chan struct{}
}

func (m *mock) serve(w http.ResponseWriter, r *http.Request) {
	m.mu.Lock()
	defer m.mu.Unlock()
	if r.Method != "POST" {
		m.methods = append(m.methods, r.Method)
		http.Error(w, "denied", 405)
		return
	}
	var msg struct {
		ID     any             `json:"id"`
		Method string          `json:"method"`
		Params json.RawMessage `json:"params"`
	}
	json.NewDecoder(r.Body).Decode(&msg)
	m.methods = append(m.methods, msg.Method)
	if r.Header.Get("Authorization") != "Bearer "+secret {
		http.Error(w, "bad", 401)
		return
	}
	if r.Header.Get("traceparent") == "" || r.Header.Get("X-Request-ID") == "" {
		http.Error(w, "missing trace", 400)
		return
	}
	if msg.Method != "initialize" && r.Header.Get("MCP-Protocol-Version") != "2025-06-18" {
		http.Error(w, "wrong protocol", 400)
		return
	}
	if m.bad == "redirect" {
		http.Redirect(w, r, "/redirected", 307)
		return
	}
	if m.bad == "timeout" && msg.Method == "initialize" {
		m.mu.Unlock()
		<-r.Context().Done()
		m.mu.Lock()
		close(m.closed)
		return
	}
	if strings.HasPrefix(msg.Method, "notifications/") {
		w.WriteHeader(202)
		return
	}
	var result any
	switch msg.Method {
	case "initialize":
		result = map[string]any{"protocolVersion": "2025-06-18", "capabilities": map[string]any{"tools": map[string]any{}}, "serverInfo": map[string]any{"name": "clickstack", "version": "2.39.1-beta"}}
		if m.bad == "server" {
			result = map[string]any{"protocolVersion": "2025-06-18", "capabilities": map[string]any{}, "serverInfo": map[string]any{"name": secret, "version": secret}}
		}
		if m.bad == "server-null" {
			result = map[string]any{"protocolVersion": "2025-06-18", "capabilities": map[string]any{}, "serverInfo": nil}
		}
		if m.bad == "server-missing" {
			result = map[string]any{"protocolVersion": "2025-06-18", "capabilities": map[string]any{}}
		}
		if m.bad == "initialize-null" {
			result = nil
		}
	case "tools/list":
		result = map[string]any{"tools": []any{map[string]any{"name": "clickstack_search", "inputSchema": map[string]any{"type": "object"}}}}
		if m.bad == "tools" {
			result = map[string]any{"tools": []any{}}
		}
		if m.bad == "pagination" {
			result = map[string]any{"tools": []any{}, "nextCursor": "unseen"}
		}
		if m.bad == "tools-null" {
			result = nil
		}
		if m.bad == "tool-null" {
			result = map[string]any{"tools": []any{nil}}
		}
	case "tools/call":
		var params struct {
			Name string         `json:"name"`
			Args map[string]any `json:"arguments"`
		}
		json.Unmarshal(msg.Params, &params)
		m.query = params.Args
		row := map[string]any{"id": strings.Repeat("b", 32), "tenant_id": "tenant-a", "project_id": "project-a"}
		if m.bad == "cross-project" {
			row["project_id"] = "another-project"
		}
		if m.bad == "cross-tenant" {
			row["tenant_id"] = "another-tenant"
		}
		if m.bad == "id" {
			row["id"] = "another-id"
		}
		if m.bad == "missing" {
			delete(row, "tenant_id")
		}
		if m.bad == "extra" {
			row["private_field"] = secret
		}
		data := []any{row}
		if m.bad == "rows" {
			data = append(data, row)
		}
		if m.bad == "empty" {
			data = []any{}
		}
		b, _ := json.Marshal(map[string]any{"result": map[string]any{"data": data}})
		text := string(b)
		if m.bad == "malformed" {
			text = "not-json " + secret
		}
		if m.bad == "oversize" {
			text = strings.Repeat(secret, 100000)
		}
		result = map[string]any{"content": []any{map[string]any{"type": "text", "text": text}}, "isError": m.bad == "tool-error"}
		if m.bad == "content" {
			result = map[string]any{"content": []any{map[string]any{"type": "image", "data": "AA==", "mimeType": "image/png"}}}
		}
		if m.bad == "search-null" {
			result = nil
		}
		if m.bad == "content-null" {
			result = map[string]any{"content": []any{nil}}
		}
	default:
		http.Error(w, "unexpected method", 400)
		return
	}
	b, _ := json.Marshal(map[string]any{"jsonrpc": "2.0", "id": msg.ID, "result": result})
	w.Header().Set("Content-Type", "text/event-stream")
	fmt.Fprintf(w, "event: message\ndata: %s\n\n", b)
}

func TestProtocolAndRead(t *testing.T) {
	m := &mock{}
	server := httptest.NewServer(http.HandlerFunc(m.serve))
	defer server.Close()
	o := valid(t)
	o.Endpoint = server.URL + "/api/mcp"
	report, err := probe(context.Background(), o)
	if err != nil {
		t.Fatal(err)
	}
	if report.Protocol != "2025-06-18" || report.Rows != 1 {
		t.Fatal("wrong summary")
	}
	want := "initialize,notifications/initialized,tools/list,tools/call"
	if strings.Join(m.methods, ",") != want {
		t.Fatalf("methods %v", m.methods)
	}
	if m.query["sourceId"] != o.Source || m.query["maxResults"] != float64(1) || m.query["columns"] != "id,tenant_id,project_id" || m.query["whereLanguage"] != "lucene" || m.query["denoise"] != false {
		t.Fatal("unsafe query")
	}
	if m.query["where"] != `tenant_id:"tenant-a" AND project_id:"project-a" AND id:"`+o.Observation+`"` {
		t.Fatal("predicate differs from exact literal filter")
	}
	b, _ := json.Marshal(report)
	if strings.Contains(string(b), secret) || strings.Contains(string(b), o.Observation) || strings.Contains(string(b), o.Tenant) {
		t.Fatal("private output")
	}
}

func TestResultFailures(t *testing.T) {
	for _, bad := range []string{"initialize-null", "server-null", "server-missing", "tools-null", "tool-null", "search-null", "content-null", "server", "pagination", "content", "extra", "tools", "cross-project", "cross-tenant", "id", "missing", "rows", "empty", "malformed", "oversize", "tool-error", "redirect"} {
		t.Run(bad, func(t *testing.T) {
			m := &mock{bad: bad}
			s := httptest.NewServer(http.HandlerFunc(m.serve))
			defer s.Close()
			o := valid(t)
			o.Endpoint = s.URL + "/api/mcp"
			_, e := probe(context.Background(), o)
			if e == nil {
				t.Fatal("bad upstream accepted")
			}
			if strings.Contains(e.Error(), secret) {
				t.Fatal("credential leaked")
			}
			if bad == "redirect" && len(m.methods) != 1 {
				t.Fatal("redirect or retry followed")
			}
		})
	}
}

func TestTimeoutCleanup(t *testing.T) {
	m := &mock{bad: "timeout", closed: make(chan struct{})}
	s := httptest.NewServer(http.HandlerFunc(m.serve))
	defer s.Close()
	o := valid(t)
	o.Endpoint = s.URL + "/api/mcp"
	ctx, cancel := context.WithTimeout(context.Background(), 50*time.Millisecond)
	defer cancel()
	if _, e := probe(ctx, o); e == nil {
		t.Fatal("timeout accepted")
	}
	select {
	case <-m.closed:
	case <-time.After(time.Second):
		t.Fatal("request not cancelled")
	}
	m.mu.Lock()
	defer m.mu.Unlock()
	initializations := 0
	for _, method := range m.methods {
		if method == "initialize" {
			initializations++
		}
	}
	if initializations != 1 {
		t.Fatal("retried")
	}
}

func TestCLIOutput(t *testing.T) {
	var out bytes.Buffer
	if code := runCLI([]string{"--unknown=" + secret}, &out); code != 1 {
		t.Fatal("bad flags succeeded")
	}
	if strings.Contains(out.String(), secret) || !strings.Contains(out.String(), "arguments") {
		t.Fatal("unsafe diagnostics")
	}
	out.Reset()
	if runCLI(nil, &out) != 1 || !strings.Contains(out.String(), "configuration") {
		t.Fatal("live opt-in missing")
	}
	m := &mock{}
	s := httptest.NewServer(http.HandlerFunc(m.serve))
	defer s.Close()
	o := valid(t)
	args := []string{"--live", "--endpoint", s.URL + "/api/mcp", "--key-file", o.KeyFile, "--source-id", o.Source, "--tenant", o.Tenant, "--project", o.Project, "--observation-id", o.Observation, "--start-time", o.Start, "--end-time", o.End}
	out.Reset()
	if runCLI(args, &out) != 0 {
		t.Fatal("valid CLI failed")
	}
	if strings.Contains(out.String(), secret) || strings.Contains(out.String(), o.Observation) || strings.Contains(out.String(), o.KeyFile) {
		t.Fatal("private CLI output")
	}
	m.mu.Lock()
	m.bad = "malformed"
	m.mu.Unlock()
	out.Reset()
	if runCLI(args, &out) != 1 || strings.Contains(out.String(), secret) {
		t.Fatal("unsafe upstream diagnostic")
	}
	key, err := os.ReadFile(o.KeyFile)
	if err != nil || string(key) != secret+"\n" {
		t.Fatal("operator key modified")
	}
}
