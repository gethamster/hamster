package main

import (
	"bytes"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"io"
	"log"
	"net/http"
	"net/url"
	"os"
	"strings"
	"time"
)

// Instrument exports process request metadata off the serving path. Missing or
// unavailable telemetry never prevents Delivery from serving its lifecycle API.
func instrumentTelemetry(next http.Handler) http.Handler {
	endpoint := os.Getenv("OTEL_EXPORTER_OTLP_ENDPOINT")
	parsed, err := url.Parse(endpoint)
	if err != nil || !telemetryOneOf(parsed.Scheme, "http", "https") || parsed.Host == "" || parsed.User != nil || parsed.RawQuery != "" || parsed.Fragment != "" {
		return next
	}
	path := os.Getenv("SYSTEM_TELEMETRY_TOKEN_FILE")
	info, err := os.Lstat(path)
	if err != nil || !info.Mode().IsRegular() || info.Mode().Perm() != 0600 || info.Size() > 512 {
		return next
	}
	raw, err := os.ReadFile(path)
	token := strings.TrimSpace(string(raw))
	if err != nil || len(token) != 43 {
		return next
	}
	queue := make(chan []byte, 256)
	client := &http.Client{Timeout: 5 * time.Second, CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}
	go func() {
		for body := range queue {
			req, err := http.NewRequest("POST", strings.TrimRight(endpoint, "/")+"/v1/traces", bytes.NewReader(body))
			if err != nil {
				continue
			}
			req.Header.Set("Authorization", "Bearer "+token)
			req.Header.Set("Content-Type", "application/json")
			response, err := client.Do(req)
			if err != nil {
				log.Print("Delivery self telemetry export unavailable")
				continue
			}
			io.Copy(io.Discard, io.LimitReader(response.Body, 4096))
			response.Body.Close()
			if response.StatusCode != 200 {
				log.Print("Delivery self telemetry export rejected")
			}
		}
	}()
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if strings.HasPrefix(r.URL.Path, "/otlp/") || telemetryOneOf(r.URL.Path, "/v1/logs", "/v1/traces", "/v1/metrics") {
			next.ServeHTTP(w, r)
			return
		}
		start := time.Now()
		status := &telemetryStatusWriter{ResponseWriter: w, code: 200}
		next.ServeHTTP(status, r)
		route := "unmatched"
		if r.URL.Path == "/healthz" {
			route = "/healthz"
		} else if strings.HasPrefix(r.URL.Path, "/v1/") {
			parts := strings.Split(strings.TrimPrefix(r.URL.Path, "/v1/"), "/")
			if telemetryOneOf(parts[0], "issues", "incidents", "inference", "findings", "events", "actions", "investigations", "telemetry", "observations") {
				route = "/v1/" + parts[0]
			}
		}
		identity := make([]byte, 24)
		if _, err := rand.Read(identity); err != nil {
			return
		}
		trace := hex.EncodeToString(identity[:16])
		span := hex.EncodeToString(identity[16:])
		attributes := []any{
			map[string]any{"key": "http.request.method", "value": map[string]string{"stringValue": r.Method}},
			map[string]any{"key": "http.route", "value": map[string]string{"stringValue": route}},
			map[string]any{"key": "http.response.status_code", "value": map[string]int{"intValue": status.code}},
		}
		record := map[string]any{"traceId": trace, "spanId": span, "name": "delivery.http.request", "startTimeUnixNano": start.UnixNano(), "endTimeUnixNano": time.Now().UnixNano(), "attributes": attributes}
		resource := map[string]any{"attributes": []any{map[string]any{"key": "service.name", "value": map[string]string{"stringValue": "delivery-bridge"}}}}
		batch := map[string]any{"resourceSpans": []any{map[string]any{"resource": resource, "scopeSpans": []any{map[string]any{"spans": []any{record}}}}}}
		body, _ := json.Marshal(batch)
		select {
		case queue <- body:
		default:
			log.Print("Delivery self telemetry queue full; sample dropped")
		}
	})
}

type telemetryStatusWriter struct {
	http.ResponseWriter
	code int
}

func (w *telemetryStatusWriter) WriteHeader(code int) {
	w.code = code
	w.ResponseWriter.WriteHeader(code)
}
func (w *telemetryStatusWriter) Unwrap() http.ResponseWriter { return w.ResponseWriter }
func (w *telemetryStatusWriter) Flush() {
	if f, ok := w.ResponseWriter.(http.Flusher); ok {
		f.Flush()
	}
}

func telemetryOneOf(value string, allowed ...string) bool {
	for _, entry := range allowed {
		if value == entry {
			return true
		}
	}
	return false
}
