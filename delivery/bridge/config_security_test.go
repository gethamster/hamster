package main

import (
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestGitConfigurationKeepsCredentialAndUpstreamScope(t *testing.T) {
	path := filepath.Join(t.TempDir(), "git.json")
	valid := gitProject{ProjectID: "team-a", UpstreamURL: "http://walgit:8080/tenant/team-a.git", UpstreamToken: strings.Repeat("x", 32), TokenSHA256: strings.Repeat("a", 64)}
	write := func(projects []gitProject, suffix string) {
		t.Helper()
		body, err := json.Marshal(struct {
			Projects []gitProject `json:"projects"`
		}{projects})
		if err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(path, append(body, suffix...), 0600); err != nil {
			t.Fatal(err)
		}
	}
	write([]gitProject{valid}, "")
	if projects, err := loadGitConfig(path); err != nil || len(projects) != 1 || projects[0] != valid {
		t.Fatalf("valid private scoped upstream rejected: %v", err)
	}
	for _, address := range []string{"127.0.0.1:17409", "127.0.0.2:80", "[::1]:17409"} {
		candidate := valid
		candidate.UpstreamURL = "http://" + address + "/tenant/team-a.git"
		write([]gitProject{candidate}, "")
		if projects, err := loadGitConfig(path); err != nil || len(projects) != 1 || projects[0] != candidate {
			t.Fatalf("native loopback upstream rejected: %s: %v", address, err)
		}
	}
	for _, url := range []string{
		"http://foreign:8080/tenant/team-a.git",
		"http://localhost:17409/tenant/team-a.git",
		"http://127.0.0.1/tenant/team-a.git",
		"http://127.0.0.1:0/tenant/team-a.git",
		"http://127.0.0.1:65536/tenant/team-a.git",
		"http://127.0.0.1:/tenant/team-a.git",
		"http://192.168.1.2:17409/tenant/team-a.git",
		"http://[::ffff:192.168.1.2]:17409/tenant/team-a.git",
		"http://[::1%25en0]:17409/tenant/team-a.git",
		"http://walgit:8080/tenant/team-b.git",
		"https://secret@source.example/tenant/team-a.git",
		"https://source.example/tenant/team-a.git?token=secret",
		"https://source.example/tenant/team-a.git#fragment",
		"%invalid",
	} {
		candidate := valid
		candidate.UpstreamURL = url
		write([]gitProject{candidate}, "")
		if _, err := loadGitConfig(path); err == nil {
			t.Fatalf("unsafe upstream accepted: %q", url)
		}
	}
	write([]gitProject{valid, valid}, "")
	if _, err := loadGitConfig(path); err == nil {
		t.Fatal("duplicate project credentials accepted")
	}
	write([]gitProject{valid}, "{}")
	if _, err := loadGitConfig(path); err == nil {
		t.Fatal("trailing configuration accepted")
	}
	for _, hash := range []string{"short", strings.Repeat("z", 64)} {
		candidate := valid
		candidate.TokenSHA256 = hash
		write([]gitProject{candidate}, "")
		if _, err := loadGitConfig(path); err == nil {
			t.Fatal("invalid credential digest accepted")
		}
	}
	if err := os.WriteFile(path, []byte(`{"unexpected":true}`), 0600); err != nil {
		t.Fatal(err)
	}
	if _, err := loadGitConfig(path); err == nil {
		t.Fatal("unknown configuration field accepted")
	}
	if _, err := loadGitConfig(path + "-missing"); err == nil {
		t.Fatal("missing configured file accepted")
	}
	if projects, err := loadGitConfig(""); err != nil || projects != nil {
		t.Fatal("disabled proxy must remain disabled")
	}
}
