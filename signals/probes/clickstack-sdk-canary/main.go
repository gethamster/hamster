// This opt-in operator probe prints verification metadata, never tool content.
package main

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"flag"
	"io"
	"net"
	"net/http"
	"net/url"
	"os"
	"regexp"
	"strings"
	"time"

	"github.com/modelcontextprotocol/go-sdk/mcp"
)

const responseLimit = 1 << 20

var identifier = regexp.MustCompile(`^[A-Za-z0-9_-]{1,128}$`)
var sourceID = regexp.MustCompile(`^[a-f0-9]{24}$`)
var observationID = regexp.MustCompile(`^[a-f0-9]{32}$`)
var keySyntax = regexp.MustCompile(`^[A-Za-z0-9_./+=-]{16,512}$`)

type options struct {
	Live                                                                bool
	Endpoint, KeyFile, Source, Tenant, Project, Observation, Start, End string
	Timeout                                                             time.Duration
}

type summary struct {
	OK       bool   `json:"ok"`
	SDK      string `json:"sdk"`
	Server   string `json:"server"`
	Protocol string `json:"protocol"`
	Tools    int    `json:"tools_count"`
	Rows     int    `json:"validated_rows"`
}

func validate(o options) error {
	if !o.Live {
		return errors.New("configuration")
	}
	u, err := url.Parse(o.Endpoint)
	if err != nil || u.Hostname() == "" || u.User != nil || u.RawQuery != "" || u.Fragment != "" || u.Path != "/api/mcp" || u.RawPath != "" {
		return errors.New("endpoint")
	}
	ip := net.ParseIP(u.Hostname())
	loopback := u.Hostname() == "localhost" || ip != nil && ip.IsLoopback()
	if u.Scheme != "https" && !(u.Scheme == "http" && loopback) {
		return errors.New("transport")
	}
	if !o.Live || o.KeyFile == "" || !sourceID.MatchString(o.Source) || !identifier.MatchString(o.Tenant) || !identifier.MatchString(o.Project) || !observationID.MatchString(o.Observation) || o.Timeout < time.Second || o.Timeout > time.Minute {
		return errors.New("configuration")
	}
	start, e1 := time.Parse(time.RFC3339, o.Start)
	end, e2 := time.Parse(time.RFC3339, o.End)
	if e1 != nil || e2 != nil || !strings.HasSuffix(o.Start, "Z") || !strings.HasSuffix(o.End, "Z") || !start.Before(end) || end.Sub(start) > 24*time.Hour || start.Before(time.Now().Add(-7*24*time.Hour)) || end.After(time.Now().Add(time.Minute)) {
		return errors.New("window")
	}
	return nil
}

func readKey(path string) (string, error) {
	before, err := os.Lstat(path)
	if err != nil || !before.Mode().IsRegular() {
		return "", errors.New("key_file")
	}
	f, err := os.Open(path)
	if err != nil {
		return "", errors.New("key_file")
	}
	defer f.Close()
	after, err := f.Stat()
	if err != nil || !os.SameFile(before, after) || !after.Mode().IsRegular() || after.Mode().Perm() != 0600 || after.Size() > 4096 {
		return "", errors.New("key_file")
	}
	b, err := io.ReadAll(io.LimitReader(f, 4097))
	if err != nil || len(b) > 4096 {
		return "", errors.New("key_file")
	}
	key := strings.TrimSuffix(strings.TrimSuffix(string(b), "\n"), "\r")
	if !keySyntax.MatchString(key) {
		return "", errors.New("key_file")
	}
	return key, nil
}

type boundedBody struct {
	io.ReadCloser
	remaining int64
}

func (b *boundedBody) Read(p []byte) (int, error) {
	if b.remaining <= 0 {
		return 0, errors.New("response_limit")
	}
	if int64(len(p)) > b.remaining {
		p = p[:b.remaining]
	}
	n, e := b.ReadCloser.Read(p)
	b.remaining -= int64(n)
	return n, e
}

type privateTransport struct {
	base                          http.RoundTripper
	endpoint, key, trace, request string
}

func (t privateTransport) RoundTrip(r *http.Request) (*http.Response, error) {
	if r.Method != http.MethodPost || r.URL.String() != t.endpoint {
		return nil, errors.New("destination")
	}
	q := r.Clone(r.Context())
	q.Header = r.Header.Clone()
	q.Header.Set("Authorization", "Bearer "+t.key)
	q.Header.Set("traceparent", t.trace)
	q.Header.Set("X-Request-ID", t.request)
	resp, err := t.base.RoundTrip(q)
	if err != nil {
		return nil, errors.New("transport")
	}
	if resp.StatusCode >= 300 {
		resp.Body.Close()
		return nil, errors.New("upstream_status")
	}
	resp.Body = &boundedBody{ReadCloser: resp.Body, remaining: responseLimit}
	return resp, nil
}

func probe(parent context.Context, o options) (summary, error) {
	if err := validate(o); err != nil {
		return summary{}, err
	}
	key, err := readKey(o.KeyFile)
	if err != nil {
		return summary{}, err
	}
	ctx, cancel := context.WithTimeout(parent, o.Timeout)
	defer cancel()
	base := http.DefaultTransport.(*http.Transport).Clone()
	base.Proxy = nil
	base.ResponseHeaderTimeout = 10 * time.Second
	base.MaxResponseHeaderBytes = 16 << 10
	base.MaxIdleConnsPerHost = 1
	// Resolve localhost to loopback without trusting the host resolver.
	base.DialContext = func(ctx context.Context, network, address string) (net.Conn, error) {
		host, port, e := net.SplitHostPort(address)
		if e != nil {
			return nil, e
		}
		if host == "localhost" {
			address = net.JoinHostPort("127.0.0.1", port)
		}
		return (&net.Dialer{Timeout: 10 * time.Second}).DialContext(ctx, network, address)
	}
	defer base.CloseIdleConnections()
	var ids [24]byte
	if _, err := rand.Read(ids[:]); err != nil {
		return summary{}, errors.New("trace")
	}
	traceID := hex.EncodeToString(ids[:16])
	spanID := hex.EncodeToString(ids[16:])
	hc := &http.Client{Transport: privateTransport{base: base, endpoint: o.Endpoint, key: key, trace: "00-" + traceID + "-" + spanID + "-01", request: traceID}, Timeout: o.Timeout, CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}
	client := mcp.NewClient(&mcp.Implementation{Name: "system-clickstack-sdk-canary", Version: "1"}, nil)
	session, err := client.Connect(ctx, &mcp.StreamableClientTransport{Endpoint: o.Endpoint, HTTPClient: hc, DisableStandaloneSSE: true, MaxRetries: -1}, nil)
	if err != nil {
		return summary{}, errors.New("initialize")
	}
	defer session.Close()
	init := session.InitializeResult()
	if init == nil || init.ServerInfo == nil || init.ServerInfo.Name != "clickstack" || init.ServerInfo.Version != "2.39.1-beta" || init.ProtocolVersion != "2025-06-18" {
		return summary{}, errors.New("server_identity")
	}
	tools, err := session.ListTools(ctx, &mcp.ListToolsParams{})
	if err != nil || tools == nil || tools.NextCursor != "" || len(tools.Tools) > 100 {
		return summary{}, errors.New("tools_list")
	}
	found := false
	for _, tool := range tools.Tools {
		if tool == nil {
			return summary{}, errors.New("tools_list")
		}
		if tool.Name == "clickstack_search" {
			found = true
		}
	}
	if !found {
		return summary{}, errors.New("required_tool")
	}
	where := `tenant_id:"` + o.Tenant + `" AND project_id:"` + o.Project + `" AND id:"` + o.Observation + `"`
	result, err := session.CallTool(ctx, &mcp.CallToolParams{Name: "clickstack_search", Arguments: map[string]any{"sourceId": o.Source, "whereLanguage": "lucene", "where": where, "columns": "id,tenant_id,project_id", "maxResults": 1, "denoise": false, "startTime": o.Start, "endTime": o.End}})
	if err != nil || result == nil || result.IsError || len(result.Content) != 1 {
		return summary{}, errors.New("search")
	}
	text, ok := result.Content[0].(*mcp.TextContent)
	if !ok || text == nil {
		return summary{}, errors.New("search_content")
	}
	var parsed struct {
		Result struct {
			Data []map[string]any `json:"data"`
		} `json:"result"`
	}
	if json.Unmarshal([]byte(text.Text), &parsed) != nil || len(parsed.Result.Data) != 1 {
		return summary{}, errors.New("search_result")
	}
	for _, row := range parsed.Result.Data {
		if len(row) != 3 || row["id"] != o.Observation || row["tenant_id"] != o.Tenant || row["project_id"] != o.Project {
			return summary{}, errors.New("row_identity")
		}
	}
	return summary{OK: true, SDK: "github.com/modelcontextprotocol/go-sdk@v1.3.1", Server: "clickstack 2.39.1-beta", Protocol: init.ProtocolVersion, Tools: len(tools.Tools), Rows: 1}, nil
}

func runCLI(args []string, out io.Writer) int {
	var o options
	fs := flag.NewFlagSet("clickstack-sdk-canary", flag.ContinueOnError)
	fs.SetOutput(io.Discard)
	fs.BoolVar(&o.Live, "live", false, "Explicitly authorize the operator read")
	fs.StringVar(&o.Endpoint, "endpoint", "", "Private HTTPS /api/mcp endpoint or loopback HTTP")
	fs.StringVar(&o.KeyFile, "key-file", "", "Existing personal key in a regular 0600 file")
	fs.StringVar(&o.Source, "source-id", "", "Known authorized source ID")
	fs.StringVar(&o.Tenant, "tenant", "", "Expected tenant identifier")
	fs.StringVar(&o.Project, "project", "", "Expected project identifier")
	fs.StringVar(&o.Observation, "observation-id", "", "Known observation ID")
	fs.StringVar(&o.Start, "start-time", "", "UTC RFC3339 window start")
	fs.StringVar(&o.End, "end-time", "", "UTC RFC3339 window end")
	fs.DurationVar(&o.Timeout, "timeout", 45*time.Second, "Total deadline, 1s through 1m")
	stage := "arguments"
	if fs.Parse(args) == nil && fs.NArg() == 0 {
		report, err := probe(context.Background(), o)
		if err == nil {
			json.NewEncoder(out).Encode(report)
			return 0
		}
		stage = err.Error()
	}
	json.NewEncoder(out).Encode(struct {
		OK    bool   `json:"ok"`
		Stage string `json:"stage"`
	}{false, stage})
	return 1
}

func main() { os.Exit(runCLI(os.Args[1:], os.Stdout)) }
