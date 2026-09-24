// Command horde-bridge exposes a narrow, project-bound API to Adam inside the cluster.
package main

import (
	"context"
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

var projectName = regexp.MustCompile(`^[a-zA-Z0-9][a-zA-Z0-9_-]{0,127}$`)

var allowedOperations = map[string]bool{
	"submit_task":    true,
	"inspect":        true,
	"summary":        true,
	"events":         true,
	"steer":          true,
	"list_workers":   true,
	"run_reconcile":  true,
	"run_checkpoint": true,
	"run_publish":    true,
	"run_main_head":  true,
	"run_events":     true,
	"resume":         true,
	"cancel":         true,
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
	bin     string
	dataDir string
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

func (b *bridge) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	if r.URL.Path == "/healthz" {
		if r.Method != http.MethodGet {
			http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
			return
		}
		connection, err := net.DialTimeout("unix", b.dataDir+"/daemon.sock", time.Second)
		if err != nil {
			http.Error(w, "Horde daemon unavailable", http.StatusServiceUnavailable)
			return
		}
		_ = connection.Close()
		w.WriteHeader(http.StatusNoContent)
		return
	}
	project, operation, ok := operationPath(r.URL.Path)
	if !ok {
		http.NotFound(w, r)
		return
	}
	if r.Method != http.MethodPost {
		http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
		return
	}
	if !b.authorized(project, r.Header.Get("Authorization")) {
		http.Error(w, "unauthorized", http.StatusUnauthorized)
		return
	}
	if r.Header.Get("Content-Type") != "application/json" {
		http.Error(w, "application/json required", http.StatusUnsupportedMediaType)
		return
	}
	var args map[string]json.RawMessage
	decoder := json.NewDecoder(http.MaxBytesReader(w, r.Body, maxBody))
	if err := decoder.Decode(&args); err != nil || args == nil {
		http.Error(w, "invalid JSON object", http.StatusBadRequest)
		return
	}
	var trailing any
	if decoder.Decode(&trailing) != io.EOF {
		http.Error(w, "trailing JSON", http.StatusBadRequest)
		return
	}
	for key := range args {
		if strings.HasPrefix(key, "_") {
			http.Error(w, "reserved argument", http.StatusBadRequest)
			return
		}
	}
	if supplied, exists := args["project"]; exists {
		var selected string
		if json.Unmarshal(supplied, &selected) != nil || selected != project {
			http.Error(w, "project scope violation", http.StatusForbidden)
			return
		}
	}
	data, err := json.Marshal(args)
	if err != nil {
		http.Error(w, "invalid arguments", http.StatusBadRequest)
		return
	}
	ctx, cancel := context.WithTimeout(r.Context(), 30*time.Minute)
	defer cancel()
	output, err := b.run(ctx, b.bin, "--data-dir", b.dataDir, "--project", project, "call", operation, string(data))
	if err != nil {
		// CLI diagnostics may include repository content or credentials. Never return them.
		log.Printf("Horde operation %s failed for project %s: %T", operation, project, err)
		http.Error(w, "Horde operation failed", http.StatusBadGateway)
		return
	}
	if len(output) > 2*maxBody || !json.Valid(output) {
		http.Error(w, "invalid Horde response", http.StatusBadGateway)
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
	server := &http.Server{
		Addr:              listen,
		Handler:           &bridge{grants: cfg.Projects, bin: binary, dataDir: dataDir, run: execute},
		ReadHeaderTimeout: 5 * time.Second,
		IdleTimeout:       30 * time.Second,
	}
	log.Printf("Horde bridge listening on %s", listen)
	log.Fatal(server.ListenAndServe())
}
