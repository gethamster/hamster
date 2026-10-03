package main

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"log"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func assertError(t *testing.T, w *httptest.ResponseRecorder, status int, code string, retryable bool) {
	t.Helper()
	var got struct {
		SchemaVersion int `json:"schema_version"`
		Error         struct {
			Code      string `json:"code"`
			Message   string `json:"message"`
			Retryable bool   `json:"retryable"`
		} `json:"error"`
	}
	if err := json.Unmarshal(w.Body.Bytes(), &got); err != nil {
		t.Fatalf("not JSON: %s", w.Body.String())
	}
	if w.Code != status || got.SchemaVersion != 1 || got.Error.Code != code || got.Error.Message == "" || got.Error.Retryable != retryable {
		t.Fatalf("unexpected error: %d %s", w.Code, w.Body.String())
	}
	if w.Header().Get("Content-Type") != "application/json" || w.Header().Get("Cache-Control") != "no-store" || w.Header().Get("X-Request-ID") == "" {
		t.Fatalf("missing contract headers: %v", w.Header())
	}
}

func TestHTTPErrorContract(t *testing.T) {
	cases := []struct {
		path, auth, body, code string
		status                 int
	}{
		{"/missing", token, `{}`, "not_found", 404},
		{"/v1/projects/team-a/operations/inspect", "", `{}`, "unauthorized", 401},
		{"/v1/projects/team-b/operations/inspect", token, `{}`, "unauthorized", 401},
		{"/v1/projects/team-a/operations/inspect", token, `{"project":"team-b"}`, "project_scope_violation", 403},
		{"/v1/projects/team-a/operations/inspect", token, `{"_admin":true}`, "invalid_request", 400},
		{"/v1/projects/team-a/operations/inspect", token, `{} {}`, "invalid_request", 400},
		{"/v1/projects/team-a/operations/inspect", token, `null`, "invalid_request", 400},
	}
	for _, c := range cases {
		t.Run(c.code+c.body, func(t *testing.T) {
			b, _ := testBridge(t)
			assertError(t, request(b, c.path, c.auth, c.body), c.status, c.code, false)
		})
	}
	b, _ := testBridge(t)
	r := httptest.NewRequest(http.MethodGet, "/v1/projects/team-a/operations/inspect", nil)
	w := httptest.NewRecorder()
	b.ServeHTTP(w, r)
	assertError(t, w, 405, "method_not_allowed", false)
	r = httptest.NewRequest(http.MethodPost, "/v1/projects/team-a/operations/inspect", strings.NewReader(`{}`))
	r.Header.Set("Authorization", "Bearer "+token)
	w = httptest.NewRecorder()
	b.ServeHTTP(w, r)
	assertError(t, w, 415, "unsupported_media_type", false)
}

func TestCorrelationValidationAndContext(t *testing.T) {
	trace := "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"
	for _, c := range []struct{ header, value string }{
		{"X-Request-ID", strings.Repeat("x", 129)}, {"X-Request-ID", "secret space"},
		{"traceparent", "00-00000000000000000000000000000000-00f067aa0ba902b7-01"},
		{"traceparent", "00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01"},
		{"traceparent", "bad"},
	} {
		b, called := testBridge(t)
		r := httptest.NewRequest("POST", "/v1/projects/team-a/operations/inspect", strings.NewReader(`{}`))
		r.Header.Set("Authorization", "Bearer "+token)
		r.Header.Set("Content-Type", "application/json")
		r.Header.Set(c.header, c.value)
		w := httptest.NewRecorder()
		b.ServeHTTP(w, r)
		assertError(t, w, 400, "invalid_request", false)
		if len(*called) > 0 {
			t.Fatal("invalid correlation reached Horde")
		}
		if strings.Contains(w.Body.String(), c.value) {
			t.Fatal("invalid header echoed")
		}
	}
	b, _ := testBridge(t)
	b.run = func(ctx context.Context, _ string, _ ...string) ([]byte, error) {
		if ctx.Value(requestIDKey) != "test-123" || ctx.Value(traceparentKey) != trace {
			t.Fatal("correlation missing from context")
		}
		deadline, ok := ctx.Deadline()
		if !ok || time.Until(deadline) > 11*time.Second {
			t.Fatal("deadline exceeds caller budget")
		}
		return []byte(`{"task":"task-1"}`), nil
	}
	r := httptest.NewRequest("POST", "/v1/projects/team-a/operations/inspect", strings.NewReader(`{}`))
	r.Header.Set("Authorization", "Bearer "+token)
	r.Header.Set("Content-Type", "application/json")
	r.Header.Set("X-Request-ID", "test-123")
	r.Header.Set("traceparent", trace)
	w := httptest.NewRecorder()
	b.ServeHTTP(w, r)
	if w.Code != 200 || w.Header().Get("X-Request-ID") != "test-123" || w.Header().Get("traceparent") != trace {
		t.Fatalf("correlation lost: %v", w)
	}
}

func TestUncertainFailureDoesNotPermitBlindRetryOrLeak(t *testing.T) {
	var logs bytes.Buffer
	previous := log.Writer()
	log.SetOutput(&logs)
	defer log.SetOutput(previous)
	for _, c := range []struct {
		output string
		err    error
		status int
		code   string
	}{
		{"provider-secret", errors.New("credential-secret"), 502, "upstream_failure"},
		{"provider-secret", context.DeadlineExceeded, 504, "outcome_unknown"},
		{"provider-secret", context.Canceled, 504, "outcome_unknown"},
		{"provider-secret", nil, 502, "invalid_upstream_response"},
	} {
		b, _ := testBridge(t)
		b.run = func(context.Context, string, ...string) ([]byte, error) { return []byte(c.output), c.err }
		w := request(b, "/v1/projects/team-a/operations/submit_task", token, `{}`)
		assertError(t, w, c.status, c.code, false)
		for _, secret := range []string{token, "provider-secret", "credential-secret"} {
			if strings.Contains(logs.String(), secret) {
				t.Fatal("secret leaked into logs")
			}
			if strings.Contains(w.Body.String(), secret) {
				t.Fatal("secret leaked")
			}
		}
	}
}

func TestHealthErrorsUseContract(t *testing.T) {
	b, _ := testBridge(t)
	b.dataDir = t.TempDir()
	r := httptest.NewRequest("GET", "/healthz", nil)
	w := httptest.NewRecorder()
	b.ServeHTTP(w, r)
	assertError(t, w, 503, "service_unavailable", true)
}

func TestOperationTimeoutCompatibility(t *testing.T) {
	if operationBudget(0, "run_publish") != 30*time.Minute || operationBudget(0, "run_checkpoint") != 30*time.Minute || operationBudget(0, "run_recover_step") != 30*time.Minute || operationBudget(0, "inspect") != 10*time.Second {
		t.Fatal("incorrect per-operation budget")
	}
	if operationBudget(3*time.Second, "run_publish") != 3*time.Second {
		t.Fatal("configured budget ignored")
	}
	for _, invalid := range []string{"-1s", "0", "garbage", "31m"} {
		if _, err := configuredTimeout(invalid); err == nil {
			t.Fatalf("accepted timeout %s", invalid)
		}
	}
	if duration, err := configuredTimeout("15s"); err != nil || duration != 15*time.Second {
		t.Fatal("valid timeout rejected")
	}
	if duration, err := configuredTimeout(""); err != nil || duration != 0 {
		t.Fatal("default timeout rejected")
	}
}

func TestOversizedBodyAndDuplicateHeadersRejected(t *testing.T) {
	for _, c := range []struct{ body, header string }{
		{`{"objective":"` + strings.Repeat("x", maxBody) + `"}`, ""},
		{`{}`, "X-Request-ID"}, {`{}`, "traceparent"},
	} {
		b, called := testBridge(t)
		r := httptest.NewRequest("POST", "/v1/projects/team-a/operations/submit_task", strings.NewReader(c.body))
		r.Header.Set("Authorization", "Bearer "+token)
		r.Header.Set("Content-Type", "application/json")
		if c.header != "" {
			r.Header.Add(c.header, "one")
			r.Header.Add(c.header, "two")
		}
		w := httptest.NewRecorder()
		b.ServeHTTP(w, r)
		assertError(t, w, 400, "invalid_request", false)
		if len(*called) > 0 {
			t.Fatal("invalid input reached Horde")
		}
	}
}

func TestHealthReady(t *testing.T) {
	dir, err := os.MkdirTemp("/tmp", "bridge-health-")
	if err != nil {
		t.Fatal(err)
	}
	defer os.RemoveAll(dir)
	listener, err := net.Listen("unix", filepath.Join(dir, "daemon.sock"))
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	b, _ := testBridge(t)
	b.dataDir = dir
	w := httptest.NewRecorder()
	b.ServeHTTP(w, httptest.NewRequest("GET", "/healthz", nil))
	if w.Code != 204 || w.Body.Len() != 0 {
		t.Fatal("healthy socket rejected")
	}
	w = httptest.NewRecorder()
	b.ServeHTTP(w, httptest.NewRequest("POST", "/healthz", nil))
	assertError(t, w, 405, "method_not_allowed", false)
}

func TestExecuteReturnsOnlyStdout(t *testing.T) {
	script := filepath.Join(t.TempDir(), "command")
	if err := os.WriteFile(script, []byte("#!/bin/sh\nprintf '{\"ok\":true}'\nprintf 'private-stderr' >&2\n"), 0700); err != nil {
		t.Fatal(err)
	}
	output, err := execute(context.Background(), script)
	if err != nil || string(output) != `{"ok":true}` {
		t.Fatalf("unexpected stdout %q %v", output, err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if _, err := execute(ctx, script); err == nil {
		t.Fatal("canceled execution succeeded")
	}
}
