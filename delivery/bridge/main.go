// Command horde-bridge exposes a narrow, project-bound API to Adam inside the cluster.
package main

import (
	"context"
	"crypto/rand"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"net"
	"net/http"
	"os"
	"os/exec"
	"regexp"
	"strings"
	"time"
)

const maxBody = 1 << 20
const defaultOperationTimeout = 30 * time.Minute
const readOperationTimeout = 10 * time.Second

type correlationKey uint8

const (
	requestIDKey correlationKey = iota
	traceparentKey
)

var requestIDPattern = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$`)
var traceparentPattern = regexp.MustCompile(`^00-[0-9a-f]{32}-[0-9a-f]{16}-[0-9a-f]{2}$`)

var projectName = regexp.MustCompile(`^[a-zA-Z0-9][a-zA-Z0-9_-]{0,127}$`)

var allowedOperations = map[string]bool{
	"submit_task":        true,
	"inspect":            true,
	"summary":            true,
	"events":             true,
	"steer":              true,
	"answer_question":    true,
	"pending_questions":  true,
	"add_steps":          true,
	"list_workers":       true,
	"run_reconcile":      true,
	"run_integrate_main": true,
	"run_recover_step":   true,
	"run_unpin_account":  true,
	"run_checkpoint":     true,
	"run_publish":        true,
	"run_main_head":      true,
	"run_events":         true,
	"run_diagnostics":    true,
	"run_changes":        true,
	"resume":             true,
	"cancel":             true,
}

type projectGrant struct {
	ProjectID   string `json:"project_id"`
	TokenSHA256 string `json:"token_sha256"`
}

type config struct {
	Projects []projectGrant `json:"projects"`
}

type bridge struct {
	grants  []projectGrant
	git     []gitProject
	bin     string
	dataDir string
	timeout time.Duration
	run     func(context.Context, string, ...string) ([]byte, error)
}

func loadConfig(path string) (config, error) {
	var cfg config
	data, err := os.ReadFile(path)
	if err != nil {
		return cfg, err
	}
	decoder := json.NewDecoder(strings.NewReader(string(data)))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(&cfg); err != nil {
		return cfg, err
	}
	if len(cfg.Projects) == 0 || len(cfg.Projects) > 1024 {
		return cfg, errors.New("configure between 1 and 1024 project grants")
	}
	seen := make(map[string]bool)
	for _, grant := range cfg.Projects {
		if !projectName.MatchString(grant.ProjectID) || seen[grant.ProjectID] {
			return cfg, errors.New("invalid or duplicate project grant")
		}
		seen[grant.ProjectID] = true
		if len(grant.TokenSHA256) != 64 {
			return cfg, errors.New("invalid bearer token hash")
		}
		if _, err := hex.DecodeString(grant.TokenSHA256); err != nil {
			return cfg, errors.New("invalid bearer token hash")
		}
	}
	return cfg, nil
}

func (b *bridge) authorized(project, authorization string) bool {
	if !strings.HasPrefix(authorization, "Bearer ") {
		return false
	}
	token := strings.TrimPrefix(authorization, "Bearer ")
	if len(token) < 32 || len(token) > 4096 || strings.TrimSpace(token) != token {
		return false
	}
	digest := sha256.Sum256([]byte(token))
	var accepted int
	for _, grant := range b.grants {
		stored, _ := hex.DecodeString(grant.TokenSHA256)
		matches := subtle.ConstantTimeCompare(stored, digest[:])
		if grant.ProjectID == project {
			accepted |= matches
		}
	}
	return accepted == 1
}

func operationPath(path string) (project, operation string, ok bool) {
	parts := strings.Split(strings.Trim(path, "/"), "/")
	if len(parts) != 5 || parts[0] != "v1" || parts[1] != "projects" || parts[3] != "operations" {
		return "", "", false
	}
	if !projectName.MatchString(parts[2]) || !allowedOperations[parts[4]] {
		return "", "", false
	}
	return parts[2], parts[4], true
}

type errorDetail struct {
	Code      string `json:"code"`
	Message   string `json:"message"`
	Retryable bool   `json:"retryable"`
}
type errorEnvelope struct {
	SchemaVersion int         `json:"schema_version"`
	Error         errorDetail `json:"error"`
}

func operationBudget(configured time.Duration, operation string) time.Duration {
	if configured > 0 {
		return configured
	}
	switch operation {
	case "inspect", "summary", "events", "list_workers", "pending_questions", "run_main_head", "run_events", "run_diagnostics", "run_changes":
		return readOperationTimeout
	default:
		return defaultOperationTimeout
	}
}

func configuredTimeout(value string) (time.Duration, error) {
	if value == "" {
		return 0, nil
	}
	duration, err := time.ParseDuration(value)
	if err != nil || duration <= 0 || duration > defaultOperationTimeout {
		return 0, errors.New("HORDE_BRIDGE_OPERATION_TIMEOUT must be positive and at most 30m")
	}
	return duration, nil
}

func writeError(w http.ResponseWriter, status int, code, message string, retryable bool) {
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(errorEnvelope{SchemaVersion: 1, Error: errorDetail{code, message, retryable}})
}

func (b *bridge) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "no-store")
	if strings.HasPrefix(r.URL.Path, "/git/") {
		b.serveGit(w, r)
		return
	}
	// Always generate a safe fallback, including for rejected caller correlation.
	var randomID [16]byte
	if _, err := rand.Read(randomID[:]); err != nil {
		writeError(w, 500, "internal_error", "Unable to allocate request identity", true)
		return
	}
	requestID := hex.EncodeToString(randomID[:])
	w.Header().Set("X-Request-ID", requestID)
	ids := r.Header.Values("X-Request-ID")
	if len(ids) > 1 || (len(ids) == 1 && !requestIDPattern.MatchString(ids[0])) {
		writeError(w, 400, "invalid_request", "Invalid request identity", false)
		return
	}
	if len(ids) == 1 {
		requestID = ids[0]
		w.Header().Set("X-Request-ID", requestID)
	}
	traces := r.Header.Values("traceparent")
	trace := ""
	if len(traces) > 1 {
		writeError(w, 400, "invalid_request", "Invalid trace context", false)
		return
	}
	if len(traces) == 1 {
		trace = traces[0]
		if !traceparentPattern.MatchString(trace) || trace[3:35] == strings.Repeat("0", 32) || trace[36:52] == strings.Repeat("0", 16) {
			writeError(w, 400, "invalid_request", "Invalid trace context", false)
			return
		}
		w.Header().Set("traceparent", trace)
	}
	ctx := context.WithValue(r.Context(), requestIDKey, requestID)
	ctx = context.WithValue(ctx, traceparentKey, trace)
	r = r.WithContext(ctx)
	if r.URL.Path == "/healthz" {
		if r.Method != http.MethodGet {
			writeError(w, 405, "method_not_allowed", "Method not allowed", false)
			return
		}
		connection, err := net.DialTimeout("unix", b.dataDir+"/daemon.sock", time.Second)
		if err != nil {
			writeError(w, 503, "service_unavailable", "Delivery daemon unavailable", true)
			return
		}
		_ = connection.Close()
		w.WriteHeader(http.StatusNoContent)
		return
	}
	project, operation, ok := operationPath(r.URL.Path)
	if !ok {
		writeError(w, 404, "not_found", "Operation not found", false)
		return
	}
	if r.Method != http.MethodPost {
		writeError(w, 405, "method_not_allowed", "Method not allowed", false)
		return
	}
	if !b.authorized(project, r.Header.Get("Authorization")) {
		writeError(w, 401, "unauthorized", "Unauthorized", false)
		return
	}
	if r.Header.Get("Content-Type") != "application/json" {
		writeError(w, 415, "unsupported_media_type", "application/json required", false)
		return
	}
	var args map[string]json.RawMessage
	decoder := json.NewDecoder(http.MaxBytesReader(w, r.Body, maxBody))
	if err := decoder.Decode(&args); err != nil || args == nil {
		writeError(w, 400, "invalid_request", "Invalid JSON object", false)
		return
	}
	var trailing any
	if decoder.Decode(&trailing) != io.EOF {
		writeError(w, 400, "invalid_request", "Trailing JSON", false)
		return
	}
	for key := range args {
		if strings.HasPrefix(key, "_") {
			writeError(w, 400, "invalid_request", "Reserved argument", false)
			return
		}
	}
	if supplied, exists := args["project"]; exists {
		var selected string
		if json.Unmarshal(supplied, &selected) != nil || selected != project {
			writeError(w, 403, "project_scope_violation", "Project scope violation", false)
			return
		}
	}
	if operation == "answer_question" {
		for _, key := range []string{"task", "question", "answer"} {
			var value string
			if json.Unmarshal(args[key], &value) != nil || strings.TrimSpace(value) == "" {
				writeError(w, 400, "invalid_request", "Task, question and answer are required", false)
				return
			}
		}
	}
	data, err := json.Marshal(args)
	if err != nil {
		writeError(w, 400, "invalid_request", "Invalid arguments", false)
		return
	}
	timeout := operationBudget(b.timeout, operation)
	ctx, cancel := context.WithTimeout(r.Context(), timeout)
	defer cancel()
	output, err := b.run(ctx, b.bin, "--data-dir", b.dataDir, "--project", project, "call", operation, string(data))
	if err != nil {
		// CLI diagnostics may include repository content or credentials. Never return them.
		log.Printf("Delivery operation=%s project=%s request_id=%s traceparent=%s failed: %T", operation, project, requestID, trace, err)
		if errors.Is(err, context.DeadlineExceeded) || errors.Is(ctx.Err(), context.DeadlineExceeded) || errors.Is(err, context.Canceled) || errors.Is(ctx.Err(), context.Canceled) {
			writeError(w, 504, "outcome_unknown", "Operation interrupted; reconcile its outcome before retrying", false)
		} else {
			writeError(w, 502, "upstream_failure", "Delivery operation failed; reconcile its outcome before retrying", false)
		}
		return
	}
	if len(output) > 2*maxBody || !json.Valid(output) {
		writeError(w, 502, "invalid_upstream_response", "Invalid Delivery response", false)
		return
	}
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "no-store")
	_, _ = w.Write(output)
}

func execute(ctx context.Context, binary string, args ...string) ([]byte, error) {
	command := exec.CommandContext(ctx, binary, args...)
	return command.Output()
}

func main() {
	value, present := os.LookupEnv("SYSTEM_SETUP_ONLY")
	setup, err := setupEnabled(value, present)
	if err != nil {
		log.Fatal(err)
	}
	if setup {
		listen := os.Getenv("HORDE_BRIDGE_LISTEN")
		if listen == "" {
			listen = "127.0.0.1:8090"
		}
		if err := serveSetup(listen); err != nil {
			log.Fatal(err)
		}
		return
	}
	configPath := os.Getenv("HORDE_BRIDGE_CONFIG")
	if configPath == "" {
		log.Fatal("HORDE_BRIDGE_CONFIG is required")
	}
	cfg, err := loadConfig(configPath)
	if err != nil {
		log.Fatal(fmt.Errorf("load bridge config: %w", err))
	}
	listen := os.Getenv("HORDE_BRIDGE_LISTEN")
	if listen == "" {
		listen = "127.0.0.1:8090"
	}
	dataDir := os.Getenv("HORDE_BRIDGE_DATA_DIR")
	if dataDir == "" {
		dataDir = "/data"
	}
	binary := os.Getenv("HORDE_BRIDGE_BIN")
	if binary == "" {
		binary = "/usr/local/bin/horde"
	}
	timeout, err := configuredTimeout(os.Getenv("HORDE_BRIDGE_OPERATION_TIMEOUT"))
	if err != nil {
		log.Fatal(err)
	}
	gitProjects, err := loadGitConfig(os.Getenv("HORDE_BRIDGE_GIT_CONFIG"))
	if err != nil {
		log.Fatal("invalid Git proxy configuration")
	}
	server := &http.Server{
		Addr:              listen,
		Handler:           instrumentTelemetry(&bridge{grants: cfg.Projects, git: gitProjects, bin: binary, dataDir: dataDir, timeout: timeout, run: execute}),
		ReadHeaderTimeout: 5 * time.Second,
		IdleTimeout:       30 * time.Second,
	}
	log.Printf("Horde bridge listening on %s", listen)
	log.Fatal(server.ListenAndServe())
}
