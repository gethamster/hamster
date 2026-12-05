package main

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

const token = "01234567" + "89abcdef0123456789abcdef"

func testBridge(t *testing.T) (*bridge, *[]string) {
	t.Helper()
	hash := sha256.Sum256([]byte(token))
	var called []string
	b := &bridge{
		grants:  []projectGrant{{ProjectID: "team-a", TokenSHA256: hex.EncodeToString(hash[:])}},
		bin:     "/usr/local/bin/horde",
		dataDir: "/data",
		run: func(_ context.Context, binary string, args ...string) ([]byte, error) {
			called = append([]string{binary}, args...)
			return []byte(`{"task":"task-1"}`), nil
		},
	}
	return b, &called
}

func request(b *bridge, path, auth, body string) *httptest.ResponseRecorder {
	reader := strings.NewReader(body)
	r := httptest.NewRequest(http.MethodPost, path, reader)
	r.Header.Set("Content-Type", "application/json")
	if auth != "" {
		r.Header.Set("Authorization", "Bearer "+auth)
	}
	w := httptest.NewRecorder()
	b.ServeHTTP(w, r)
	return w
}

func TestProjectBoundOperation(t *testing.T) {
	b, called := testBridge(t)
	w := request(b, "/v1/projects/team-a/operations/submit_task", token, `{"objective":"fix it","repo":"/repos/a","request_id":"once"}`)
	if w.Code != http.StatusOK || !strings.Contains(w.Body.String(), `"task":"task-1"`) {
		t.Fatalf("response: %d %s", w.Code, w.Body.String())
	}
	if len(*called) != 8 || (*called)[0] != b.bin || (*called)[2] != b.dataDir || (*called)[4] != "team-a" || (*called)[6] != "submit_task" {
		t.Fatalf("unexpected project-bound command: %q", *called)
	}
}

func TestRunMainHeadUsesProjectBoundOperation(t *testing.T) {
	b, called := testBridge(t)
	w := request(b, "/v1/projects/team-a/operations/run_main_head", token, `{"run_id":"run-1"}`)
	if w.Code != http.StatusOK || len(*called) != 8 || (*called)[4] != "team-a" || (*called)[6] != "run_main_head" {
		t.Fatalf("run main head was not project bound: status=%d command=%q", w.Code, *called)
	}
}

func TestPendingQuestionsUsesProjectBoundReadOperation(t *testing.T) {
	b, called := testBridge(t)
	w := request(b, "/v1/projects/team-a/operations/pending_questions", token, `{"task":"run-1"}`)
	if w.Code != http.StatusOK || len(*called) != 8 || (*called)[4] != "team-a" || (*called)[6] != "pending_questions" || (*called)[7] != `{"task":"run-1"}` {
		t.Fatalf("pending questions must use the owning project and task: status=%d command=%q", w.Code, *called)
	}
	if operationBudget(0, "pending_questions") != readOperationTimeout {
		t.Fatal("pending questions must use the bounded read deadline")
	}
	for _, check := range []struct {
		path, body string
		status     int
	}{
		{"team-b", `{"task":"run-1"}`, http.StatusUnauthorized},
		{"team-a", `{"task":"run-1","project":"team-b"}`, http.StatusForbidden},
		{"team-a", `{"task":"run-1","_admin":true}`, http.StatusBadRequest},
	} {
		other, rejected := testBridge(t)
		response := request(other, "/v1/projects/"+check.path+"/operations/pending_questions", token, check.body)
		if response.Code != check.status || len(*rejected) != 0 {
			t.Fatalf("unsafe question inspection reached daemon: status=%d command=%q", response.Code, *rejected)
		}
	}
}

func TestAnswerQuestionRequiresExplicitTaskAndProject(t *testing.T) {
	b, called := testBridge(t)
	w := request(b, "/v1/projects/team-a/operations/answer_question", token, `{"task":"run-1","question":"question-1","answer":"Proceed","human":true}`)
	if w.Code != http.StatusOK || len(*called) != 8 || (*called)[4] != "team-a" || (*called)[6] != "answer_question" {
		t.Fatalf("answer must use authorized project: %d %q", w.Code, *called)
	}
	for _, check := range []struct {
		path, body string
		status     int
	}{
		{"team-b", `{"task":"run-1","question":"q","answer":"yes"}`, http.StatusUnauthorized},
		{"team-a", `{"task":"run-1","question":"q","answer":"yes","project":"team-b"}`, http.StatusForbidden},
		{"team-a", `{"question":"q","answer":"yes"}`, http.StatusBadRequest},
		{"team-a", `{"task":"run-1","question":"q","answer":" "}`, http.StatusBadRequest},
	} {
		other, rejected := testBridge(t)
		response := request(other, "/v1/projects/"+check.path+"/operations/answer_question", token, check.body)
		if response.Code != check.status || len(*rejected) != 0 {
			t.Fatalf("unsafe answer reached daemon: %d %q", response.Code, *rejected)
		}
	}
}

func TestRunDiagnosticsIsProjectBoundAndUsesReadDeadline(t *testing.T) {
	b, called := testBridge(t)
	w := request(b, "/v1/projects/team-a/operations/run_diagnostics", token, `{"task":"run-1","limit":20}`)
	if w.Code != http.StatusOK || len(*called) != 8 || (*called)[4] != "team-a" || (*called)[6] != "run_diagnostics" {
		t.Fatalf("diagnostics must use the authorized project: status=%d command=%q", w.Code, *called)
	}
	if operationBudget(0, "run_diagnostics") != 10*time.Second {
		t.Fatal("diagnostics must use the bounded read deadline")
	}
	for _, test := range []struct {
		path, body string
		status     int
	}{
		{"/v1/projects/team-b/operations/run_diagnostics", `{"task":"run-1"}`, http.StatusUnauthorized},
		{"/v1/projects/team-a/operations/run_diagnostics", `{"task":"run-1","project":"team-b"}`, http.StatusForbidden},
		{"/v1/projects/team-a/operations/run_diagnostics", `{"task":"run-1","_admin":true}`, http.StatusBadRequest},
	} {
		other, rejected := testBridge(t)
		if response := request(other, test.path, token, test.body); response.Code != test.status || len(*rejected) != 0 {
			t.Fatalf("diagnostics must reject unauthorized context before dispatch: %d %q", response.Code, *rejected)
		}
	}
}

func TestRecoverStepRequiresProjectGrant(t *testing.T) {
	b, called := testBridge(t)
	path := "/v1/projects/team-a/operations/run_recover_step"
	w := request(b, path, token, `{"task":"run-1","step":"implement","expected_run_head":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","expected_worker_head":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","validation":["cargo","test","--locked"],"idempotency_key":"recover-once"}`)
	if w.Code != http.StatusOK || len(*called) != 8 || (*called)[4] != "team-a" || (*called)[6] != "run_recover_step" {
		t.Fatalf("step recovery was not project bound: status=%d command=%q", w.Code, *called)
	}
	*called = nil
	w = request(b, path, token, `{"project":"team-b","task":"run-1"}`)
	if w.Code != http.StatusForbidden || len(*called) != 0 {
		t.Fatal("cross-project recovery reached the controller")
	}
}

func TestUnpinAccountRequiresProjectGrant(t *testing.T) {
	b, called := testBridge(t)
	path := "/v1/projects/team-a/operations/run_unpin_account"
	w := request(b, path, token, `{"task":"run-1","expected_account":"old","idempotency_key":"once"}`)
	if w.Code != http.StatusOK || len(*called) != 8 || (*called)[4] != "team-a" || (*called)[6] != "run_unpin_account" {
		t.Fatalf("account unpin was not project bound: status=%d command=%q", w.Code, *called)
	}
	*called = nil
	w = request(b, path, token, `{"project":"team-b","task":"run-1"}`)
	if w.Code != http.StatusForbidden || len(*called) != 0 {
		t.Fatal("cross-project account unpin reached the controller")
	}
}

func TestAddRevisionStepRequiresProjectGrant(t *testing.T) {
	b, called := testBridge(t)
	path := "/v1/projects/team-a/operations/add_steps"
	w := request(b, path, token, `{"task":"run-1","steps":[{"id":"feedback-revision-1","kind":"agent"}]}`)
	if w.Code != http.StatusOK || len(*called) != 8 || (*called)[4] != "team-a" || (*called)[6] != "add_steps" {
		t.Fatalf("revision step was not project bound: status=%d command=%q", w.Code, *called)
	}
	*called = nil
	w = request(b, path, token, `{"project":"team-b","task":"run-1"}`)
	if w.Code != http.StatusForbidden || len(*called) != 0 {
		t.Fatal("cross-project revision reached the controller")
	}
}

func TestIntegrateMainRequiresProjectGrant(t *testing.T) {
	b, called := testBridge(t)
	path := "/v1/projects/team-a/operations/run_integrate_main"
	w := request(b, path, token, `{"task":"run-1","expected_head":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","expected_main_head":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}`)
	if w.Code != http.StatusOK || len(*called) != 8 || (*called)[4] != "team-a" || (*called)[6] != "run_integrate_main" {
		t.Fatalf("integration was not project bound: status=%d command=%q", w.Code, *called)
	}
	*called = nil
	w = request(b, path, token, `{"project":"team-b","task":"run-1"}`)
	if w.Code != http.StatusForbidden || len(*called) != 0 {
		t.Fatal("cross-project integration reached the controller")
	}
}

func TestRunEventsUsesProjectBoundOperation(t *testing.T) {
	b, called := testBridge(t)
	w := request(b, "/v1/projects/team-a/operations/run_events", token, `{"task":"run-1","after":0}`)
	if w.Code != http.StatusOK || len(*called) != 8 || (*called)[4] != "team-a" || (*called)[6] != "run_events" {
		t.Fatalf("run events was not project bound: status=%d command=%q", w.Code, *called)
	}
}

func TestUnauthorizedAndCrossProjectRequestsNeverReachHorde(t *testing.T) {
	b, called := testBridge(t)
	cases := []struct {
		path string
		auth string
		body string
		code int
	}{
		{"/v1/projects/team-a/operations/inspect", "", `{}`, http.StatusUnauthorized},
		{"/v1/projects/team-b/operations/inspect", token, `{}`, http.StatusUnauthorized},
		{"/v1/projects/team-a/operations/inspect", "wrong-token", `{}`, http.StatusUnauthorized},
		{"/v1/projects/team-a/operations/account_grant", token, `{}`, http.StatusNotFound},
		{"/v1/projects/team-a/operations/inspect", token, `{"project":"team-b"}`, http.StatusForbidden},
		{"/v1/projects/team-a/operations/inspect", token, `{"_admin":true}`, http.StatusBadRequest},
		{"/v1/projects/team-a/operations/inspect", token, `{"task":"one"}{"task":"two"}`, http.StatusBadRequest},
	}
	for _, c := range cases {
		w := request(b, c.path, c.auth, c.body)
		if w.Code != c.code {
			t.Errorf("%s: got %d, want %d", c.path, w.Code, c.code)
		}
	}
	if len(*called) != 0 {
		t.Fatalf("unauthorized operation reached Horde: %q", *called)
	}
}

func TestConfigRejectsDuplicateProjectAndBadHashes(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "grants.json")
	hash := sha256.Sum256([]byte(token))
	good := hex.EncodeToString(hash[:])
	for _, content := range []string{
		`{"projects":[{"project_id":"a","token_sha256":"bad"}]}`,
		`{"projects":[{"project_id":"a","token_sha256":"` + good + `"},{"project_id":"a","token_sha256":"` + good + `"}]}`,
		`{"projects":[{"project_id":"../a","token_sha256":"` + good + `"}]}`,
	} {
		if err := os.WriteFile(path, []byte(content), 0600); err != nil {
			t.Fatal(err)
		}
		if _, err := loadConfig(path); err == nil {
			t.Fatalf("accepted invalid config: %s", content)
		}
	}
}
