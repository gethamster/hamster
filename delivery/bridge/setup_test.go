package main

import (
	"context"
	"encoding/json"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"syscall"
	"testing"
	"time"
)

func TestSetupFlagRequiresExplicitValue(t *testing.T) {
	for _, value := range []string{"", "0", "1", "true", " 1", "2"} {
		enabled, err := setupEnabled(value, true)
		if value == "0" || value == "1" {
			if err != nil || enabled != (value == "1") {
				t.Fatalf("valid flag %q rejected", value)
			}
		} else if err == nil {
			t.Fatalf("ambiguous flag %q accepted", value)
		}
	}
	if enabled, err := setupEnabled("", false); err != nil || enabled {
		t.Fatal("unset flag must preserve configured startup")
	}
}

func TestBridgeSetupProcess(t *testing.T) {
	if os.Getenv("BRIDGE_SETUP_TEST_CHILD") == "1" {
		main()
		os.Exit(0)
	}
	reservation, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	address := reservation.Addr().String()
	reservation.Close()
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	command := exec.CommandContext(ctx, os.Args[0], "-test.run=^TestBridgeSetupProcess$")
	command.Env = []string{"BRIDGE_SETUP_TEST_CHILD=1", "SYSTEM_SETUP_ONLY=1", "HORDE_BRIDGE_LISTEN=" + address}
	if err := command.Start(); err != nil {
		t.Fatal(err)
	}
	defer command.Process.Kill()
	client := &http.Client{Timeout: time.Second}
	for {
		response, err := client.Get("http://" + address + "/healthz")
		if err == nil {
			response.Body.Close()
			if response.StatusCode != 200 {
				t.Fatal("setup process unhealthy")
			}
			break
		}
		if ctx.Err() != nil {
			t.Fatal("setup readiness timeout")
		}
		time.Sleep(10 * time.Millisecond)
	}
	response, err := client.Post("http://"+address+"/v1/projects/test/operations/submit_task", "application/json", nil)
	if err != nil {
		t.Fatal(err)
	}
	response.Body.Close()
	if response.StatusCode != 503 {
		t.Fatal("setup process admitted work")
	}
	if err := command.Process.Signal(syscall.SIGTERM); err != nil {
		t.Fatal(err)
	}
	if err := command.Wait(); err != nil {
		t.Fatalf("SIGTERM did not exit cleanly: %v", err)
	}
}

func TestSetupServerQuiescesOnContextCancellation(t *testing.T) {
	reservation, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	address := reservation.Addr().String()
	reservation.Close()
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	terminal := make(chan error, 1)
	go func() { terminal <- serveSetupContext(ctx, address) }()
	deadline := time.Now().Add(5 * time.Second)
	client := &http.Client{Timeout: time.Second}
	for {
		response, err := client.Get("http://" + address + "/healthz")
		if err == nil {
			response.Body.Close()
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("setup readiness timeout")
		}
		time.Sleep(10 * time.Millisecond)
	}
	cancel()
	select {
	case err := <-terminal:
		if err != nil {
			t.Fatal(err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("setup shutdown timed out")
	}
	if err := serveSetupContext(context.Background(), "invalid"); err == nil {
		t.Fatal("invalid listener accepted")
	}
}

func TestSetupBindCannotExposeAConfiguredApi(t *testing.T) {
	for _, address := range []string{"127.0.0.1:17402", "[::1]:17402"} {
		if err := validateSetupBind(address); err != nil {
			t.Fatal(err)
		}
	}
	for _, address := range []string{"0.0.0.0:17402", "localhost:17402", "[::]:17402", "127.0.0.1:80", "bad"} {
		if err := validateSetupBind(address); err == nil {
			t.Fatalf("unsafe bind accepted: %s", address)
		}
	}
}

func TestUnconfiguredBridgeAdmitsOnlyPrivateHealth(t *testing.T) {
	for _, path := range []string{"/", "/healthz", "/setup/status"} {
		response := httptest.NewRecorder()
		setupHandler(response, httptest.NewRequest(http.MethodGet, path, nil))
		if response.Code != http.StatusOK || response.Header().Get("Cache-Control") != "no-store" {
			t.Fatalf("health %s: %d", path, response.Code)
		}
		var status map[string]any
		if err := json.Unmarshal(response.Body.Bytes(), &status); err != nil || status["configured"] != false || status["execution_enabled"] != false {
			t.Fatal("health must report unconfigured, execution-disabled status")
		}
		head := httptest.NewRecorder()
		setupHandler(head, httptest.NewRequest(http.MethodHead, path, nil))
		if head.Code != http.StatusOK || head.Body.Len() != 0 {
			t.Fatal("HEAD health must have no body")
		}
	}
	for _, path := range []string{"/v1/projects/example/operations/submit_task", "/git/example/info/refs", "/healthz"} {
		response := httptest.NewRecorder()
		request := httptest.NewRequest(http.MethodPost, path, nil)
		request.Header.Set("Authorization", "Bearer synthetic-not-an-identity")
		setupHandler(response, request)
		if response.Code != http.StatusServiceUnavailable {
			t.Fatalf("work %s admitted: %d", path, response.Code)
		}
	}
}
