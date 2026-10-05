package main

import (
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"net"
	"net/http"
	"net/url"
	"os"
	"strconv"
	"strings"
	"time"
)

type gitProject struct {
	ProjectID     string `json:"project_id"`
	UpstreamURL   string `json:"upstream_url"`
	UpstreamToken string `json:"upstream_token"`
	TokenSHA256   string `json:"token_sha256"`
}

func loadGitConfig(path string) ([]gitProject, error) {
	if path == "" {
		return nil, nil
	}
	data, err := os.ReadFile(path)
	if err != nil {
		return nil, err
	}
	var config struct {
		Projects []gitProject `json:"projects"`
	}
	decoder := json.NewDecoder(strings.NewReader(string(data)))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(&config); err != nil {
		return nil, err
	}
	if decoder.Decode(new(any)) != io.EOF {
		return nil, errors.New("trailing Git proxy configuration")
	}
	seen := map[string]bool{}
	for _, project := range config.Projects {
		upstream, err := url.Parse(project.UpstreamURL)
		if err != nil || !projectName.MatchString(project.ProjectID) || seen[project.ProjectID] ||
			len(project.UpstreamToken) < 32 || len(project.TokenSHA256) != 64 || upstream.User != nil ||
			upstream.RawQuery != "" || upstream.Fragment != "" ||
			!gitUpstreamTransport(upstream) ||
			upstream.Host == "" || !strings.HasSuffix(upstream.Path, "/"+project.ProjectID+".git") {
			return nil, errors.New("invalid scoped Git proxy configuration")
		}
		if _, err := hex.DecodeString(project.TokenSHA256); err != nil {
			return nil, err
		}
		seen[project.ProjectID] = true
	}
	return config.Projects, nil
}

func gitUpstreamTransport(upstream *url.URL) bool {
	if upstream.Scheme == "https" {
		return true
	}
	if upstream.Scheme != "http" {
		return false
	}
	if upstream.Host == "walgit:8080" {
		return true
	}
	address := net.ParseIP(upstream.Hostname())
	port, err := strconv.ParseUint(upstream.Port(), 10, 16)
	return address != nil && address.IsLoopback() && err == nil && port != 0
}

func (b *bridge) serveGit(w http.ResponseWriter, r *http.Request) {
	parts := strings.Split(strings.TrimPrefix(r.URL.Path, "/git/"), "/")
	if len(parts) < 2 || !projectName.MatchString(parts[0]) || r.URL.RawPath != "" {
		writeError(w, 404, "not_found", "Git route not found", false)
		return
	}
	projectID := parts[0]
	suffix := strings.Join(parts[1:], "/")
	valid := r.Method == http.MethodGet && suffix == "info/refs"
	if valid {
		query := r.URL.Query()
		values := query["service"]
		valid = len(query) == 1 && len(values) == 1 && (values[0] == "git-upload-pack" || values[0] == "git-receive-pack")
	} else {
		valid = r.Method == http.MethodPost && (suffix == "git-upload-pack" || suffix == "git-receive-pack") && r.URL.RawQuery == ""
	}
	if !valid {
		writeError(w, 404, "not_found", "Git operation not found", false)
		return
	}
	var selected *gitProject
	for index := range b.git {
		if b.git[index].ProjectID == projectID {
			selected = &b.git[index]
			break
		}
	}
	authorization := r.Header.Get("Authorization")
	if _, password, ok := r.BasicAuth(); ok {
		authorization = "Bearer " + password
	}
	if selected == nil || !(&bridge{grants: []projectGrant{{ProjectID: projectID, TokenSHA256: selected.TokenSHA256}}}).authorized(projectID, authorization) {
		w.Header().Set("WWW-Authenticate", `Basic realm="horde-git"`)
		writeError(w, 401, "unauthorized", "Git project credential required", false)
		return
	}
	encoding := r.Header.Get("Content-Encoding")
	if encoding != "" && encoding != "gzip" && encoding != "identity" {
		writeError(w, 415, "unsupported_encoding", "Git request encoding unsupported", false)
		return
	}
	upstream, err := http.NewRequestWithContext(r.Context(), r.Method, selected.UpstreamURL+"/"+suffix, http.MaxBytesReader(w, r.Body, 64<<20))
	if err != nil {
		writeError(w, 502, "service_unavailable", "Git source unavailable", true)
		return
	}
	upstream.URL.RawQuery = r.URL.RawQuery
	for _, key := range []string{"Content-Type", "Content-Encoding", "Accept", "Git-Protocol", "User-Agent"} {
		if value := r.Header.Get(key); value != "" {
			upstream.Header.Set(key, value)
		}
	}
	upstream.Header.Set("Authorization", "Bearer "+selected.UpstreamToken)
	client := &http.Client{Timeout: 30 * time.Minute, CheckRedirect: func(_ *http.Request, _ []*http.Request) error { return http.ErrUseLastResponse }}
	response, err := client.Do(upstream)
	if err != nil {
		writeError(w, 502, "service_unavailable", "Git source unavailable", true)
		return
	}
	defer response.Body.Close()
	if response.StatusCode >= 300 && response.StatusCode < 400 {
		writeError(w, 502, "source_redirect_rejected", "Git source redirect rejected", false)
		return
	}
	w.Header().Set("Content-Type", response.Header.Get("Content-Type"))
	w.WriteHeader(response.StatusCode)
	_, _ = io.Copy(w, io.LimitReader(response.Body, 64<<20))
}
