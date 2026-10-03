package main

import (
	"crypto/sha256"
	"encoding/hex"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

func TestGitProxyScopesCredentialsAndRepository(t *testing.T) {
	calls := 0
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls++
		if r.URL.Path != "/local/hello.git/info/refs" || r.Header.Get("Authorization") != "Bearer upstream-only" {
			t.Errorf("wrong scoped upstream request: %s", r.URL.Path)
		}
		w.Header().Set("Content-Type", "application/x-git-upload-pack-advertisement")
		_, _ = w.Write([]byte("git-data"))
	}))
	defer upstream.Close()
	sum := sha256.Sum256([]byte(token))
	b := &bridge{git: []gitProject{{ProjectID: "hello", UpstreamURL: upstream.URL + "/local/hello.git", UpstreamToken: "upstream-only", TokenSHA256: hex.EncodeToString(sum[:])}}}
	for _, path := range []string{"/git/hello/info/refs?service=git-upload-pack", "/git/notes/info/refs?service=git-upload-pack", "/git/hello/policy"} {
		req := httptest.NewRequest("GET", path, nil)
		req.SetBasicAuth("worker", token)
		w := httptest.NewRecorder()
		b.ServeHTTP(w, req)
		if strings.Contains(path, "/hello/info/refs") && (w.Code != 200 || w.Body.String() != "git-data") {
			t.Fatalf("valid Git fetch rejected: %d %s", w.Code, w.Body.String())
		}
		if !strings.Contains(path, "/hello/info/refs") && w.Code == 200 {
			t.Fatal("repository or admin scope escaped")
		}
	}
	if calls != 1 {
		t.Fatalf("denied calls reached WALGIT: %d", calls)
	}
	req := httptest.NewRequest("GET", "/git/hello/info/refs?service=git-upload-pack", nil)
	w := httptest.NewRecorder()
	b.ServeHTTP(w, req)
	if w.Code != 401 || calls != 1 || w.Header().Get("WWW-Authenticate") != `Basic realm="horde-git"` {
		t.Fatal("anonymous request reached WALGIT")
	}
}

func TestGitProxyRejectsRedirects(t *testing.T) {
	destination := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { t.Error("credential-bearing redirect followed") }))
	defer destination.Close()
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { http.Redirect(w, r, destination.URL, 302) }))
	defer upstream.Close()
	sum := sha256.Sum256([]byte(token))
	b := &bridge{git: []gitProject{{ProjectID: "hello", UpstreamURL: upstream.URL + "/local/hello.git", UpstreamToken: "upstream-only", TokenSHA256: hex.EncodeToString(sum[:])}}}
	req := httptest.NewRequest("GET", "/git/hello/info/refs?service=git-upload-pack", nil)
	req.SetBasicAuth("worker", token)
	w := httptest.NewRecorder()
	b.ServeHTTP(w, req)
	if w.Code != http.StatusBadGateway {
		t.Fatalf("redirect not held: %d", w.Code)
	}
}

func TestGitProxyPreservesSupportedContentEncoding(t *testing.T) {
	sum := sha256.Sum256([]byte(token))
	for _, encoding := range []string{"gzip", "identity", "br"} {
		t.Run(encoding, func(t *testing.T) {
			calls := 0
			upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				calls++
				if r.Header.Get("Content-Encoding") != encoding {
					t.Error("encoding lost")
				}
				body, _ := io.ReadAll(r.Body)
				if string(body) != "compressed-bytes" {
					t.Error("body altered")
				}
				w.WriteHeader(200)
			}))
			defer upstream.Close()
			b := &bridge{git: []gitProject{{ProjectID: "hello", UpstreamURL: upstream.URL + "/local/hello.git", UpstreamToken: "upstream-only", TokenSHA256: hex.EncodeToString(sum[:])}}}
			req := httptest.NewRequest("POST", "/git/hello/git-upload-pack", strings.NewReader("compressed-bytes"))
			req.SetBasicAuth("worker", token)
			req.Header.Set("Content-Encoding", encoding)
			w := httptest.NewRecorder()
			b.ServeHTTP(w, req)
			if encoding == "br" {
				if w.Code != 415 || calls != 0 {
					t.Fatal("unsupported encoding forwarded")
				}
			} else if w.Code != 200 || calls != 1 {
				t.Fatal("supported encoding rejected")
			}
		})
	}
}
