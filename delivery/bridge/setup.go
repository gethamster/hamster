package main

import (
	"context"
	"encoding/json"
	"errors"
	"net"
	"net/http"
	"os"
	"os/signal"
	"strconv"
	"syscall"
	"time"
)

func setupEnabled(value string, present bool) (bool, error) {
	if !present || value == "0" {
		return false, nil
	}
	if value == "1" {
		return true, nil
	}
	return false, errors.New("SYSTEM_SETUP_ONLY must be 0 or 1")
}

func validateSetupBind(address string) error {
	host, port, err := net.SplitHostPort(address)
	ip := net.ParseIP(host)
	number, portErr := strconv.Atoi(port)
	if err != nil || ip == nil || !ip.IsLoopback() || portErr != nil || number < 1024 || number > 65535 {
		return errors.New("unconfigured bridge requires a loopback address and an unprivileged port")
	}
	return nil
}

func setupHandler(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "no-store")
	healthy := (r.Method == http.MethodGet || r.Method == http.MethodHead) &&
		(r.URL.Path == "/" || r.URL.Path == "/healthz" || r.URL.Path == "/setup/status")
	if !healthy {
		writeError(w, http.StatusServiceUnavailable, "setup_required", "Tenant setup is required", false)
		return
	}
	w.WriteHeader(http.StatusOK)
	if r.Method != http.MethodHead {
		_ = json.NewEncoder(w).Encode(struct {
			Status           string `json:"status"`
			Configured       bool   `json:"configured"`
			ExecutionEnabled bool   `json:"execution_enabled"`
		}{Status: "setup_required"})
	}
}

func serveSetup(listen string) error {
	if err := validateSetupBind(listen); err != nil {
		return err
	}
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	return serveSetupContext(ctx, listen)
}

func serveSetupContext(ctx context.Context, listen string) error {
	listener, err := net.Listen("tcp", listen)
	if err != nil {
		return err
	}
	server := &http.Server{Handler: http.HandlerFunc(setupHandler), ReadHeaderTimeout: 5 * time.Second,
		IdleTimeout: 30 * time.Second, WriteTimeout: 5 * time.Second, MaxHeaderBytes: 16 * 1024}
	terminal := make(chan error, 1)
	go func() { terminal <- server.Serve(listener) }()
	select {
	case err := <-terminal:
		if errors.Is(err, http.ErrServerClosed) {
			return nil
		}
		return err
	case <-ctx.Done():
		shutdown, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		defer cancel()
		return server.Shutdown(shutdown)
	}
}
