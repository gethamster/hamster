import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";
import { createServer } from "vite";
import { noToast, toastGone, toastWith } from "./toasts.mjs";

const server = await createServer({ root: fileURLToPath(new URL("..", import.meta.url)), server: { host: "127.0.0.1", port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome", headless: true });
const page = await browser.newPage({ viewport: { width: 1280, height: 850 } });
page.setDefaultTimeout(10000);
const errors = [];
page.on("pageerror", error => errors.push(error.message));
const reply = (route, data) => route.fulfill({ contentType: "application/json", body: JSON.stringify(data) });
const origin = server.resolvedUrls.local[0];
const traceId = "1".repeat(32);
const spanId = "2".repeat(16);
const childId = "3".repeat(16);
const timestamp = new Date(Date.now() - 60_000).toISOString();
const scope = "product";
const environment = "qa";
const trace = { trace_id: traceId, span_id: spanId, timestamp, operation: "POST /jobs", service: "queue", status: "error", duration_ms: 250, scope, environment, attributes: { "http.response.status_code": "503" } };
const incident = { id: "incident-1", issue_id: "issue-1", status: "open", opened_at: timestamp, summary: "Queue errors", scope, environment };
const suggestion = { id: "suggestion-1", kind: "metric", title: "Investigate queue latency", status: "suggested", summary: "p95 increased in QA.\n\nHypotheses\n\n- A slow consumer\n- A smaller pool" };
let proposal;
let extraSuggestions = [];
const citedIncident = "7d1f6a0c-3b52-4c0e-9a51-2f7c8e4b1d90";
let suggestionReads = 0;
let handoff;
let failRetry = 0;
const retries = [];
const failedReport = { id: "suggestion-failed", kind: "feedback", title: "Export stops", status: "failed", summary: "This investigation took longer than 5 minutes, so Hamster stopped it.", created_at: "2026-12-30T07:00:00Z", finished_at: "2026-12-30T07:05:00Z", can_retry: true };
const traceRequests = [];
const metricRequests = [];
const base = "/api/v1/organizations/org-1/projects/11111111-1111-4111-8111-111111111111/telemetry";
let releaseRead = false;
let telemetryReads = 0;
const projectId = "11111111-1111-4111-8111-111111111111";
const documentId = "22222222-2222-4222-8222-222222222222";
const revision = "33333333-3333-4333-8333-333333333333";
const document = { id: documentId, path: "guidance/latency.md", title: "Latency guidance", type: "guidance", standing: "proposed", revision, content: "Keep interaction acknowledgment fast." };
let releaseDecision;
const decisionGate = new Promise(resolve => { releaseDecision = resolve; });
let releaseKnowledge;
const knowledgeGate = new Promise(resolve => { releaseKnowledge = resolve; });
let holdKnowledge = false;
let denyKnowledge = false;
let failMore = false;
let failMetrics = false;
let failInvestigate = false;
let failSuggestions = 0;
let failFeedback = 0;
let feedbackReports = [];
const feedbackReport = { id: "report-1", reportId: "report-1", installationId: null, sender: "This installation", operation: null, sourceRevision: null, body: "The export button does nothing.", kind: "bug", createdAt: timestamp, started: false, threadId: null };
let workUnavailable = false;
let failWork = false;
let shipping = {
  status: "verified",
  thread_id: "ship-1",
  commit: "a".repeat(40),
  rationale: "Charge once after the gateway accepts",
};
let failReloads = false;
let refuseClose = false;
let failStart = false;
let uncertainStart = false;
let uncertainInvestigate = false;
const failure = (route, status, error) => route.fulfill({ status, contentType: "application/json", body: JSON.stringify({ error }) });
const painted = () => page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const listPanel = page.locator('[data-panel-id="list"]');
const detailPanel = page.locator('[data-panel-id="detail"]');


await page.route("**/api/**", route => reply(route, []));
await page.route("**/auth/session", route => reply(route, {
  user: { id: "owner", name: "Owner" }, csrfToken: "fixture",
  organizations: [{ id: "org-1", name: "Fixture" }],
  projects: [{ id: "11111111-1111-4111-8111-111111111111", orgId: "org-1", name: "Studio", telemetryConfigured: true, canManageAccess: true, maintenanceFeedback: true }, { id: "44444444-4444-4444-8444-444444444444", orgId: "org-1", name: "Empty project" }],
}));
await page.route("**/api/v1/projects?*", route => reply(route, [{ id: projectId, name: "Studio" }]));
let savedAlert;
let alertProjectsAvailable = true;
const otherProject = "44444444-4444-4444-8444-444444444444";
const otherAlert = { id: "other-alert", name: "Other project alert", projectId: otherProject, agentId: "agent-1", environment: "production", service: "other", kind: "log_count", message: "other", threshold: 0, windowSeconds: 60, durationSeconds: 0, enabled: true, lastEvaluatedAt: null, lastValue: null, lastDeliveryAt: null, lastDeliveryError: null, deliveryPending: false };
await page.route("**/api/v1/alerts**", route => {
  if (route.request().method() === "GET") return reply(route, {
    projects: alertProjectsAvailable ? [{ id: projectId, orgId: "org-1", name: "Studio" }, { id: otherProject, orgId: "org-1", name: "Empty project" }] : [],
    agents: [{ id: "agent-1", label: "Operations bot", projectIds: [projectId, otherProject], webhookHost: "bot.example.com" }],
    destinations: [], items: alertProjectsAvailable ? savedAlert ? [otherAlert, savedAlert] : [otherAlert] : [],
  });
  savedAlert = { ...route.request().postDataJSON(), id: "created-alert", lastEvaluatedAt: null, lastValue: null, lastDeliveryAt: null, lastDeliveryError: null, deliveryPending: false };
  return reply(route, savedAlert);
});

await page.route("**/knowledge/**", async route => {
  const path = new URL(route.request().url()).pathname;
  if (path.endsWith("/decisions")) { await decisionGate; const input = route.request().postDataJSON(); return reply(route, { fileId: input.fileId, action: input.action, reviewedRevision: input.revision, revision }); }
  if (holdKnowledge) await knowledgeGate;
  if (denyKnowledge) return route.fulfill({ status: 403, contentType: "application/json", body: JSON.stringify({ error: "Knowledge access removed." }) });
  if (path.endsWith(documentId)) return reply(route, { document, revision, head: revision, canDecide: true, canEdit: false, links: { outgoing: [], backlinks: [], unresolved: [] }, history: [], receipts: [] });
  return reply(route, { documents: [document] });
});
await page.route(url => url.pathname.startsWith(base), async route => {
  if (route.request().method() === "GET") telemetryReads++;
  const url = new URL(route.request().url());
  const params = Object.fromEntries(url.searchParams);
  const path = url.pathname.slice(base.length);
  switch (path) {
    case "/sources": return reply(route, { scopes: [scope, "inference"], items: [{ scope, environment }] });
    case "/traces":
      traceRequests.push(params);
      if (params.q === "slow") return;
      if (params.cursor) {
        assert.equal(params.cursor, "trace-page-2");
        assert.equal(params.q, traceId);
        if (failMore) return failure(route, 500, "More traces could not load.");
        return reply(route, { items: [{ ...trace, trace_id: "a".repeat(32), operation: "GET /status" }] });
      }
      return reply(route, { items: [trace], next_cursor: params.q === traceId ? "trace-page-2" : null });
    case `/traces/${traceId}`:
      assert.equal(params.scope, scope);
      assert.equal(params.environment, environment);
      return reply(route, { trace_id: traceId, spans: [
        trace, { ...trace, operation: "Generate response", span_id: childId, parent_span_id: spanId, attributes: { "inference.first_token_ms": "20", "gen_ai.request.model": "model-a" } },
      ] });
    case `/traces/${traceId}/errors`: return reply(route, { available: true, items: [], truncated: false });
    case "/errors":
      assert.equal(params.q, undefined, "Error search is client-side");
      return reply(route, { items: [{ event_id: "error-1", component: "queue", operation: "lease.renew", error_code: "lock_renewal_failed", message: "mutation lock could not be renewed", count: 2, first_seen: timestamp, last_seen: timestamp, scope, environment }] });
    case "/metrics":
      if (failMetrics) return failure(route, 500, "Metrics could not load.");
      return reply(route, { items: [{ name: "queue.latency", type: "exponential_histogram", unit: "ms", description: "Queue latency" }] });
    case "/metrics/series":
      metricRequests.push(params);
      return reply(route, { step_seconds: 60, attributes: [{ name: "region", values: ["west", "east"] }],
        series: [{ label: "queue", points: [
          { timestamp: new Date(Date.parse(params.start) + 60000).toISOString(), value: 0 },
          { timestamp: new Date(Date.parse(params.start) + 120000).toISOString(), value: null },
          { timestamp: new Date(Date.parse(params.start) + 180000).toISOString(), value: 35 },
        ] }] });
    case "/handoff": return reply(route, handoff ?? { on: true, operator: true, canManage: false, active: true, stopped: null });
    case "/investigate": {
      const input = route.request().postDataJSON();
      if (input.kind === "feedback") {
        retries.push(input.evidence);
        if (failRetry) return failure(route, failRetry, failRetry === 504 ? "The new investigation may have started. Check the suggestions before asking again." : "This feedback report was withdrawn, so it cannot be investigated again.");
        const retry = { ...failedReport, id: "suggestion-retry", status: "pending", summary: "The export stops.", finished_at: null, can_retry: false };
        extraSuggestions = [retry, ...extraSuggestions.map(item => item.id === input.evidence.investigationId ? { ...item, can_retry: false } : item)];
        return reply(route, retry);
      }
      assert.equal(input.kind, "metric");
      assert.equal(input.evidence.group_by, "service.name");
      assert.equal(input.evidence.aggregation, "p99");
      assert.equal(route.request().headers()["x-studio-csrf"], "fixture");
      if (uncertainInvestigate) return failure(route, 504, "The investigation request may have gone through. Check the suggestions before asking again.");
      if (failInvestigate) return failure(route, 500, "The investigation could not start.");
      proposal = suggestion;
      return reply(route, suggestion);
    }
    case "/suggestions":
      suggestionReads++;
      if (failSuggestions) return failure(route, failSuggestions, failSuggestions === 403 ? "Signals access removed." : "Suggestions could not load.");
      return reply(route, { items: [...(proposal ? [proposal] : []), ...extraSuggestions] });
    case "/feedback":
      if (failFeedback) return failure(route, failFeedback, failFeedback === 403 ? "Feedback access removed." : "Feedback could not load.");
      return reply(route, feedbackReports);
    case "/suggestions/suggestion-1/start":
      assert.match(route.request().postDataJSON().operationId, /^[a-f0-9-]{36}$/);
      if (uncertainStart) return failure(route, 503, "The thread may have started. Check the suggestions before starting it again.");
      if (failStart) return failure(route, 500, "The thread could not start.");
      proposal = { ...suggestion, status: "started", thread_id: "thread-1" };
      return reply(route, proposal);
    case "/incidents/incident-1": return reply(route, incident);
    case "/incidents/incident-1/close":
      assert.match(route.request().postDataJSON().operationId, /^[a-f0-9-]{36}$/);
      assert.equal(route.request().postDataJSON().reason, "Fixed by the cache release.");
      if (refuseClose) return failure(route, 409, "This incident changed. Reload it, then try again.");
      return reply(route, {});
    case "/incidents/incident-1/work":
      releaseRead = true;
      if (failWork) return failure(route, 500, "Linked work could not load.");
      if (failReloads) return failure(route, 500, "Incidents could not reload.");
      return reply(route, {
        thread_id: "thread-1",
        analysis_outcome: "suggested",
        shipping,
        ...(workUnavailable && { status: "unavailable" }),
        releases: [{ build_id: "build-1", commit_sha: "f".repeat(40), stage: "deployed", artifacts: [{ name: "package", sha256: "e".repeat(64) }] }],
      });
    case "/issues/issue-1":
      if (failReloads) return failure(route, 500, "Incidents could not reload.");
      return reply(route, { issue: { id: "issue-1", summary: "Queue errors", scope, environment }, finding: { id: "finding-1" },
        occurrences: [{ failed: true, observed_at: timestamp, source_ref: `clickstack:source:trace:${traceId}:span:${childId}` }],
        incidents: [incident], investigations: [], resolutions: [] });
    case "":
      if (failReloads && params.view === "incidents") return failure(route, 500, "Incidents could not reload.");
      return reply(route, { items: params.view === "incidents" ? [incident] : [] });
    default: throw new Error(`Unexpected telemetry route ${path}`);
  }
});

try {
  await page.goto(`${origin}#signals`);
  const tabs = page.getByRole("tablist", { name: "Signals views" });
  await tabs.waitFor();
  assert.deepEqual(await tabs.getByRole("tab").allTextContents(), ["Traces", "Metrics", "Errors", "Incidents", "Alerts"]);
  await tabs.getByRole("tab", { name: "Alerts", exact: true }).click();
  await page.getByText("No alerts configured", { exact: true }).waitFor();
  const addAlert = page.getByRole("button", { name: "Add alert", exact: true });
  assert.equal(await addAlert.locator("xpath=ancestor::header").getByRole("heading", { name: "Signals", exact: true }).count(), 1, "Alerts uses the shared page header add placement");
  assert.equal(await page.getByRole("link", { name: "Manage destinations", exact: true }).count(), 0);
  for (const viewport of [{ width: 1440, height: 1000 }, { width: 390, height: 844 }]) {
    await page.setViewportSize(viewport);
    for (const dark of [false, true]) {
      await page.locator("html").evaluate((element, dark) => element.classList.toggle("dark", dark), dark);
      await painted();
      const centered = await listPanel.locator('.empty-list').evaluate(empty => { const text = empty.querySelector('[data-slot="empty-description"]'); const box = empty.getBoundingClientRect(); const label = text.getBoundingClientRect(); return Math.abs(label.x + label.width / 2 - box.x - box.width / 2) < 1 && Math.abs(label.y + label.height / 2 - box.y - box.height / 2) < 1; });
      assert.ok(centered, "Alerts uses the centered shared empty state");
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
      if (process.env.SIGNALS_ALERTS_EVIDENCE_DIR) {
        await mkdir(process.env.SIGNALS_ALERTS_EVIDENCE_DIR, { recursive: true });
        await page.screenshot({ path: `${process.env.SIGNALS_ALERTS_EVIDENCE_DIR}/signals-alerts-empty-${viewport.width}-${dark ? "dark" : "light"}.png`, animations: "disabled" });
      }
    }
  }
  await page.locator("html").evaluate(element => element.classList.remove("dark"));
  await addAlert.click();
  const newAlert = page.getByRole("form", { name: "New alert", exact: true });
  await newAlert.getByLabel("Name", { exact: true }).fill("An unsaved alert");
  assert.equal(await addAlert.isDisabled(), true, "The plus does not replace an open form");
  await newAlert.getByRole("button", { name: "Cancel", exact: true }).click();
  await page.getByText("No alerts configured", { exact: true }).waitFor();
  assert.equal(savedAlert, undefined, "Cancel records no alert");
  await page.setViewportSize({ width: 1280, height: 850 });
  await tabs.getByRole("tab", { name: "Traces", exact: true }).click();
  await page.getByRole("button", { name: "Open POST /jobs" }).waitFor();
  await page.getByRole("button", { name: "Open POST /jobs" }).click();
  await detailPanel.getByRole("button", { name: "Create alert", exact: true }).click();
  assert.equal(new URLSearchParams(new URL(page.url()).hash.slice(1)).get("view"), "alerts");
  const contextualForm = page.getByRole("form", { name: "Create alert", exact: true });
  await contextualForm.getByText("Studio · queue · qa", { exact: true }).waitFor();
  await contextualForm.getByText("HTTP 503 count", { exact: true }).waitFor();
  assert.equal(await contextualForm.getByLabel("Service", { exact: true }).count(), 0);
  assert.equal(await contextualForm.getByRole("combobox", { name: "Project", exact: true }).count(), 0);
  assert.equal(await contextualForm.getByLabel("Count above", { exact: true }).inputValue(), "0");
  await contextualForm.getByRole("combobox", { name: "Send to", exact: true }).click();
  await page.getByRole("option", { name: "Operations bot · bot.example.com", exact: true }).click();
  if (process.env.SIGNALS_ALERT_SCREENSHOT) await page.screenshot({ path: process.env.SIGNALS_ALERT_SCREENSHOT });
  await contextualForm.getByRole("button", { name: "Edit condition", exact: true }).click();
  assert.equal(await contextualForm.getByLabel("Service", { exact: true }).inputValue(), "queue");
  assert.equal(await contextualForm.getByLabel("Environment", { exact: true }).inputValue(), "qa");
  assert.equal(await contextualForm.getByLabel("HTTP status", { exact: true }).inputValue(), "503");
  await contextualForm.getByRole("button", { name: "Save", exact: true }).click();
  await page.getByText("HTTP 503 on queue", { exact: true }).waitFor();
  assert.equal(savedAlert.projectId, projectId);
  assert.equal(savedAlert.statusCode, 503);
  assert.equal(savedAlert.service, "queue");
  assert.equal(savedAlert.environment, "qa");
  assert.equal(await page.getByText("Other project alert", { exact: true }).count(), 0);
  await tabs.getByRole("tab", { name: "Errors", exact: true }).click();
  await page.getByRole("button", { name: "Open mutation lock could not be renewed", exact: true }).click();
  await detailPanel.getByRole("button", { name: "Create alert", exact: true }).click();
  const errorForm = page.getByRole("form", { name: "Create alert", exact: true });
  await errorForm.getByText('Log message “mutation lock could not be renewed”', { exact: true }).waitFor();
  assert.equal(await errorForm.getByLabel("Exact message", { exact: true }).count(), 0);
  await errorForm.getByRole("button", { name: "Edit condition", exact: true }).click();
  assert.equal(await errorForm.getByLabel("Exact message", { exact: true }).inputValue(), "mutation lock could not be renewed");
  assert.equal(await errorForm.getByLabel("Service", { exact: true }).inputValue(), "queue");
  await tabs.getByRole("tab", { name: "Traces", exact: true }).click();
  await page.getByRole("button", { name: "Open POST /jobs" }).waitFor();
  await tabs.getByRole("tab", { name: "Alerts", exact: true }).click();
  assert.equal(await page.getByRole("form", { name: "Create alert", exact: true }).count(), 0, "leaving Alerts discards an unsaved contextual draft");
  await tabs.getByRole("tab", { name: "Traces", exact: true }).click();
  await page.getByRole("button", { name: "Open POST /jobs" }).waitFor();
  const initialPadding = await page.locator(".page-shell").evaluate(element => getComputedStyle(element).padding);
  const first = traceRequests.at(-1);
  assert.equal(Date.parse(first.end) - Date.parse(first.start), 3600000);

  await page.getByRole("button", { name: "Filters", exact: true }).click();
  const inferenceTraces = page.waitForRequest(request => {
    const url = new URL(request.url());
    return url.pathname === `${base}/traces` && url.searchParams.get("scope") === "inference";
  });
  const filterPanel = page.getByRole("dialog", { name: "Filters" });
  await filterPanel.getByRole("combobox", { name: "Telemetry source" }).click();
  await page.getByRole("option", { name: "Inference", exact: true }).click();
  await inferenceTraces;
  await page.getByRole("option").first().waitFor({ state: "detached" });
  await page.keyboard.press("Escape");
  await filterPanel.waitFor({ state: "detached" });
  await page.getByRole("combobox", { name: "Telemetry source" }).click();
  await page.getByRole("option", { name: "All", exact: true }).click();
  await page.getByRole("button", { name: "Open POST /jobs" }).waitFor();

  await page.evaluate(() => { window.retainedTrace = document.querySelector('[aria-label="Open POST /jobs"]'); });
  await page.getByRole("button", { name: "Knowledge", exact: true }).click();
  await page.getByRole("button", { name: "Latency guidance", exact: true }).click();
  await page.getByRole("textbox", { name: "Search knowledge" }).fill("guidance");
  await page.getByRole("button", { name: "Accept", exact: true }).click();
  const decision = page.waitForResponse(response => response.url().endsWith("/knowledge/decisions"));
  await page.getByRole("button", { name: "Signals", exact: true }).click();
  await page.getByRole("button", { name: "Open POST /jobs" }).waitFor();
  assert.equal(await page.evaluate(() => window.retainedTrace === document.querySelector('[aria-label="Open POST /jobs"]')), true, "Signals preserves the loaded row DOM while inactive");
  assert.equal(await page.locator(".page-shell").evaluate(element => getComputedStyle(element).padding), initialPadding, "hidden Knowledge panes do not change the active page layout");
  releaseDecision();
  await decision;
  await painted();
  assert.ok(new URL(page.url()).hash.startsWith("#signals"), "a hidden Knowledge mutation must not take over navigation");
  holdKnowledge = true;
  const returnPaint = await page.evaluate(async () => {
    const start = performance.now();
    document.querySelector('nav[aria-label="Knowledge"] button').click();
    await new Promise(requestAnimationFrame);
    await new Promise(requestAnimationFrame);
    return performance.now() - start;
  });
  console.log(`Retained Knowledge return painted in ${returnPaint.toFixed(1)} ms with revalidation held.`);
  assert.equal(await page.getByRole("textbox", { name: "Search knowledge" }).inputValue(), "guidance", "Knowledge keeps its search while revalidation is pending");
  await page.getByRole("region", { name: "Document review", exact: true }).getByRole("button", { name: "Reject", exact: true }).waitFor();
  assert.equal(await page.getByText("Keep interaction acknowledgment fast.", { exact: true }).isVisible(), true, "the loaded document remains visible without waiting for revalidation");
  denyKnowledge = true;
  releaseKnowledge();
  await page.getByText("Knowledge access removed.", { exact: true }).first().waitFor();
  assert.equal(await page.getByText("Keep interaction acknowledgment fast.", { exact: true }).count(), 0, "authorization denial discards retained document content");
  await page.getByRole("button", { name: "Signals", exact: true }).click();

  const search = page.getByRole("textbox", { name: "Search traces" });
  const slow = page.waitForRequest(request => new URL(request.url()).searchParams.get("q") === "slow");
  await search.fill("slow");
  await slow;
  const cancelled = page.waitForEvent("requestfailed", request => new URL(request.url()).searchParams.get("q") === "slow");
  await search.fill(traceId);
  await cancelled;
  failMore = true;
  await page.getByRole("button", { name: "Load more" }).click();
  await toastWith(page, "More traces could not load.").waitFor();
  assert.equal(await listPanel.locator('[role="alert"]').count(), 0, "a failed Load more toasts instead of leaving an inline alert");
  failMore = false;
  await listPanel.getByRole("button", { name: "Retry", exact: true }).click();
  await page.getByRole("button", { name: "Open GET /status" }).waitFor();
  await page.getByRole("button", { name: "Open POST /jobs" }).click();
  await page.getByRole("button", { name: /Generate response/ }).click();
  await page.getByText("First token", { exact: true }).waitFor();
  assert.equal(await detailPanel.getByRole("button", { name: "Create alert", exact: true }).count(), 0, "non-HTTP spans cannot invent a status condition");
  assert.ok(new URLSearchParams(new URL(page.url()).hash.slice(1)).get("span").includes(childId));
  await page.reload();
  await page.getByText("First token", { exact: true }).waitFor();

  failMetrics = true;
  await tabs.getByRole("tab", { name: "Metrics" }).click();
  await listPanel.getByRole("alert").filter({ hasText: "Metrics could not load." }).waitFor();
  assert.equal(await toastWith(page, "Metrics could not load.").count(), 0, "a first-load failure stays in place of the list, not in a toast");
  failMetrics = false;
  await listPanel.getByRole("button", { name: "Retry", exact: true }).click();
  await page.getByRole("button", { name: "Open queue.latency" }).click();
  const chart = page.getByRole("figure", { name: "Metric time series" });
  await chart.waitFor();
  assert.equal(await chart.locator("svg circle").count(), 2, "a gap splits the two measured samples");
  await page.getByText("Chart values", { exact: true }).click();
  await page.getByRole("cell", { name: "No sample", exact: true }).waitFor();
  await page.getByRole("combobox", { name: "Aggregation" }).click();
  await page.getByRole("option", { name: "p99", exact: true }).click();
  await page.getByRole("combobox", { name: "Group by" }).click();
  await page.getByRole("option", { name: "Service", exact: true }).click();
  await chart.waitFor();
  assert.equal(metricRequests.at(-1).group_by, "service.name");
  // An investigation whose outcome is not known says so in the detail panel, never in a toast; the next request clears it.
  uncertainInvestigate = true;
  await page.getByRole("button", { name: "Investigate", exact: true }).click();
  await detailPanel.locator('.uncertain-line[role="alert"]').filter({ hasText: "The investigation request may have gone through." }).waitFor();
  await noToast(page, "an investigation whose outcome is not known shows inline, not in a toast");
  uncertainInvestigate = false;
  failInvestigate = true;
  await page.getByRole("button", { name: "Investigate", exact: true }).click();
  const investigateToast = toastWith(page, "The investigation could not start.");
  await investigateToast.waitFor();
  assert.equal(await detailPanel.locator('[role="alert"]').count(), 0, "a failed investigation toasts instead of leaving an inline alert");
  assert.equal(await investigateToast.getByRole("button").count(), 0, "a failed investigation toast offers no action; the page’s Investigate button is the retry");
  failInvestigate = false;
  failSuggestions = 500;
  const investigated = page.waitForResponse(response => response.url().endsWith(`${base}/investigate`) && response.status() === 200);
  const firstSuggestions = page.waitForResponse(response => response.url().endsWith(`${base}/suggestions`) && response.status() === 500);
  await page.getByRole("button", { name: "Investigate", exact: true }).click();
  await investigated;
  // Dismissal must land well before the toast's own 4-second timer would remove it.
  await page.locator('[data-sonner-toast][data-removed="false"]').filter({ hasText: "The investigation could not start." }).waitFor({ state: "detached", timeout: 2000 });
  await firstSuggestions;
  await detailPanel.getByRole("alert").filter({ hasText: "Suggestions could not load." }).waitFor();
  assert.equal(await detailPanel.getByRole("button", { name: "Start Thread", exact: true }).count(), 1, "a failed first suggestions read keeps the suggestion just created and its Start Thread");
  assert.match(await detailPanel.locator(".signal-suggestion p").filter({ hasText: "p95 increased in QA." }).innerText(), /Hypotheses\n\n- A slow consumer\n- A smaller pool$/, "a suggestion keeps the lines of its analysis");
  failSuggestions = 0;
  // A Start Thread whose outcome is not known says so in the suggestion, never in a toast; the next start clears it.
  uncertainStart = true;
  await page.getByRole("button", { name: "Start Thread", exact: true }).click();
  const startUncertain = detailPanel.locator('li .uncertain-line[role="alert"]').filter({ hasText: "The thread may have started." });
  await startUncertain.waitFor();
  await noToast(page, "a Start Thread whose outcome is not known shows inline, not in a toast");
  uncertainStart = false;
  // A failed Start Thread toasts; the next successful start dismisses that toast before its own timer would.
  failStart = true;
  await page.getByRole("button", { name: "Start Thread", exact: true }).click();
  const startFailure = page.locator('[data-sonner-toast][data-removed="false"]').filter({ hasText: "The thread could not start." });
  await startFailure.waitFor();
  assert.equal(await startUncertain.count(), 0, "the next Start Thread clears the line about the last one");
  failStart = false;
  extraSuggestions = [{ ...suggestion, id: "suggestion-pending", status: "pending", title: "Pending check" }];
  const started = page.waitForResponse(response => response.url().endsWith(`${base}/suggestions/suggestion-1/start`) && response.status() === 200);
  await page.getByRole("button", { name: "Start Thread", exact: true }).click();
  await started;
  await startFailure.waitFor({ state: "detached", timeout: 2000 });
  await page.getByRole("link", { name: "Open Thread" }).waitFor();
  await detailPanel.getByText("Pending check", { exact: true }).waitFor();

  failSuggestions = 500;
  await page.waitForResponse(response => response.url().endsWith(`${base}/suggestions`) && response.status() === 500);
  await painted();
  assert.equal(await page.getByRole("link", { name: "Open Thread" }).count(), 1, "a failed poll keeps the retained suggestions");
  assert.equal(await detailPanel.locator('[role="alert"]').count(), 0, "a failed poll with retained suggestions shows nothing inline");
  assert.equal(await toastWith(page, "Suggestions could not load.").count(), 0, "a failed poll never toasts");
  failSuggestions = 403;
  await detailPanel.getByRole("alert").filter({ hasText: "Signals access removed." }).waitFor();
  assert.equal(await page.getByRole("link", { name: "Open Thread" }).count(), 0, "lost access drops the retained suggestions");
  const retrySuggestions = detailPanel.getByRole("button", { name: "Retry", exact: true });
  await retrySuggestions.waitFor();
  failSuggestions = 0;
  extraSuggestions = [];
  await retrySuggestions.click();
  await page.getByRole("link", { name: "Open Thread" }).waitFor();
  const settledSuggestionReads = suggestionReads;
  await page.waitForTimeout(4500);
  assert.equal(suggestionReads, settledSuggestionReads, "suggestions polling stops once all items are settled");
  // A failed report says why and when, and Try again asks once. A failed trace has no Try again.
  extraSuggestions = [failedReport, { ...failedReport, id: "suggestion-old", kind: "trace", title: "Old trace", finished_at: null, can_retry: false },
    { ...failedReport, id: "suggestion-cited", kind: "trace", status: "suggested", title: "Claims fail", summary: `Claims fail.\n\nIncident: https://hamster.example/projects/${projectId}/incidents/${citedIncident}`, can_retry: false }];
  handoff = { on: false, canManage: true };
  const row = title => detailPanel.locator("li.signal-suggestion").filter({ hasText: title });
  const reopen = async () => {
    await page.reload();
    await page.getByRole("button", { name: /Suggested Threads/ }).click();
    await row("Export stops").first().waitFor();
  };
  await reopen();
  await detailPanel.getByRole("link", { name: "Telemetry settings" }).waitFor();
  assert.equal(await detailPanel.getByRole("link", { name: "Telemetry settings" }).getAttribute("href"), `#settings/projects/${projectId}/telemetry`, "the notice opens the page that turns investigations on");
  assert.equal(await detailPanel.getByRole("button", { name: "Try again", exact: true }).count(), 0, "no Try again while nothing would run it");
  handoff = undefined;
  await reopen();
  const tryAgain = detailPanel.getByRole("button", { name: "Try again", exact: true });
  await tryAgain.waitFor();
  assert.equal(await tryAgain.count(), 1, "only the failed report offers Try again");
  assert.match(await row("Export stops").innerText(), /Investigation failed .*\d.*\n+This investigation took longer than 5 minutes/, "a failed row says when and why");
  assert.match(await row("Old trace").innerText(), /Investigation failed · Asked /, "a row with no saved end says when it was asked");
  assert.match(await row("Claims fail").getByRole("link", { name: "View incident", exact: true }).getAttribute("href"), new RegExp(`${projectId}.*${citedIncident}|${citedIncident}.*${projectId}`), "the answer opens the incident it names");
  assert.doesNotMatch(await row("Claims fail").innerText(), /https:/, "the address is a link, not text");
  failRetry = 409;
  await tryAgain.click();
  await toastWith(page, "was withdrawn").waitFor();
  failRetry = 504;
  await tryAgain.click();
  await row("Export stops").locator('.uncertain-line[role="alert"]').filter({ hasText: "may have started" }).waitFor();
  failRetry = 0;
  retries.length = 0;
  await tryAgain.dblclick();
  await row("Export stops").filter({ hasText: "Investigating" }).waitFor();
  await painted();
  assert.deepEqual(retries, [{ investigationId: "suggestion-failed" }], "two clicks ask once");
  assert.equal(await tryAgain.count(), 0, "a report that was tried again has no second Try again");
  extraSuggestions = [];
  // The Feedback poll keeps its list the same way: a failed poll is quiet, a refusal replaces it.
  const feedbackList = detailPanel.getByRole("region", { name: "Feedback", exact: true });
  feedbackReports = [feedbackReport];
  await feedbackList.getByText(feedbackReport.body, { exact: true }).waitFor();
  failFeedback = 500;
  await page.waitForResponse(response => response.url().endsWith(`${base}/feedback`) && response.status() === 500);
  await painted();
  assert.equal(await feedbackList.getByText(feedbackReport.body, { exact: true }).count(), 1, "a failed poll keeps the Feedback list");
  assert.equal(await feedbackList.locator('[role="alert"]').count(), 0, "a failed Feedback poll shows nothing inline");
  assert.equal(await toastWith(page, "Feedback could not load.").count(), 0, "a failed Feedback poll never toasts");
  failFeedback = 403;
  await feedbackList.getByRole("alert").filter({ hasText: "Feedback access removed." }).waitFor();
  assert.equal(await feedbackList.getByText(feedbackReport.body, { exact: true }).count(), 0, "lost access drops the Feedback list");
  failFeedback = 0;
  await feedbackList.getByText(feedbackReport.body, { exact: true }).waitFor();
  feedbackReports = [];
  workUnavailable = true;

  await tabs.getByRole("tab", { name: "Incidents" }).click();
  await page.getByRole("button", { name: "Open Queue errors" }).click();
  await page.getByText("Deployment verified", { exact: true }).waitFor();
  assert.equal(await page.getByText("Analysis recommends work", { exact: true }).count(), 1);
  assert.equal(await page.getByText("Merge that shipped the failing revision", { exact: true }).count(), 1);
  const mergeBrief = detailPanel.getByText(
    "Merge thread brief: Charge once after the gateway accepts", { exact: true },
  );
  assert.equal(await mergeBrief.count(), 1);
  const shippingLink = detailPanel.getByRole("link", { name: "Open merge thread", exact: true });
  assert.equal(await shippingLink.count(), 1);
  assert.equal(await shippingLink.getAttribute("href"), "#thread=ship-1");
  assert.equal(releaseRead, true);
  await page.getByRole("button", { name: "Close incident", exact: true }).waitFor();
  assert.equal(await page.getByText("Recovery observed", { exact: true }).count(), 0);
  await page.getByText("Release verification is temporarily unavailable.", { exact: true }).waitFor();
  failWork = true;
  const failedRetry = page.waitForResponse(response => response.url().endsWith(`${base}/incidents/incident-1/work`) && response.status() === 500);
  await detailPanel.getByRole("button", { name: "Retry", exact: true }).click();
  await failedRetry;
  await toastWith(page, "Linked work could not load.").waitFor();
  await painted();
  assert.equal(await page.getByText("Deployment verified", { exact: true }).count(), 1, "a failed timeline Retry keeps the timeline");
  assert.equal(await detailPanel.locator('[role="alert"]').count(), 0, "a failed timeline Retry with the timeline on screen toasts instead of an inline alert");
  failWork = false;
  // Scrolling the form under a hovered toast keeps it alive over the submit button.
  await page.mouse.move(0, 0);
  await toastGone(page, "Linked work could not load.");

  await page.getByRole("button", { name: "Close incident", exact: true }).click();
  const closureReason = page.getByRole("textbox", { name: "Closure reason" });
  await closureReason.fill("Fixed by the cache release.");
  refuseClose = true;
  await detailPanel.getByRole("button", { name: "Close incident", exact: true }).click();
  const closeRefusal = detailPanel.getByRole("alert").filter({ hasText: "This incident changed. Reload it, then try again." });
  await closeRefusal.waitFor();
  assert.equal(await closureReason.getAttribute("aria-describedby"), await closeRefusal.getAttribute("id"), "a refused close stays at the form and describes the reason field");
  assert.equal(await toastWith(page, "This incident changed.").count(), 0, "a refused close is not a toast");
  refuseClose = false;
  failReloads = true;
  const reloadPaths = [base, `${base}/issues/issue-1`, `${base}/incidents/incident-1/work`];
  const failedReloads = reloadPaths.map(path => page.waitForResponse(response => {
    const url = new URL(response.url());
    return url.pathname === path && response.request().method() === "GET" && response.status() === 500;
  }));
  const submitClose = detailPanel.getByRole("button", { name: "Close incident", exact: true });
  await Promise.all([...failedReloads, submitClose.click()]);
  const closedReload = toastWith(page, "Incident closed, but the latest incident could not be loaded. Refresh to see it.");
  await closedReload.waitFor();
  assert.equal(await toastWith(page, "Incident closed, but").count(), 1, "the failed reloads after a close make one toast");
  assert.equal(await closedReload.getAttribute("data-type"), "warning", "a failed reload after a close warns rather than errors");
  assert.match(await closedReload.locator("[data-description]").innerText(), /Incidents could not reload\./, "the reload warning keeps the server's reason");
  await painted();
  assert.equal(await detailPanel.getByText("Closed", { exact: true }).count(), 1, "a close whose reload failed still shows the incident closed");
  assert.equal(await detailPanel.getByRole("button", { name: "Close incident", exact: true }).count(), 0, "a close whose reload failed does not offer Close incident again");
  assert.equal(await detailPanel.getByText(/^Recovery is recorded after/).count(), 0, "a close whose reload failed drops the recovery line");
  assert.equal(await detailPanel.locator('[role="alert"]').count(), 0, "a reload after a close that fails with the incident on screen toasts instead of an inline alert");
  assert.equal(await page.getByText("Deployment verified", { exact: true }).count(), 1, "a failed reload after a close keeps the timeline");
  const failedPersonRetry = page.waitForResponse(response => response.url().endsWith(`${base}/incidents/incident-1/work`) && response.status() === 500);
  await detailPanel.getByRole("button", { name: "Retry", exact: true }).click();
  await failedPersonRetry;
  const retryFailure = toastWith(page, "Incidents could not reload.").filter({ hasNotText: "Incident closed, but" });
  await retryFailure.waitFor();
  await painted();
  assert.equal(await retryFailure.getAttribute("data-type"), "error", "a failed Retry after a close errors");
  assert.equal(await closedReload.count(), 1, "a failed Retry does not replace the warning from the close");
  failReloads = false;
  shipping = { status: "unknown" };
  const unknownShipping = page.waitForResponse(response => response.url().endsWith(`${base}/incidents/incident-1/work`) && response.ok());
  await detailPanel.getByRole("button", { name: "Retry", exact: true }).click();
  await unknownShipping;
  await painted();
  assert.equal(await detailPanel.getByText("No verified merge thread", { exact: true }).count(), 0);
  assert.equal(await shippingLink.count(), 0);
  assert.equal(await mergeBrief.count(), 0);
  assert.equal(await detailPanel.getByText("Analysis recommends work", { exact: true }).count(), 1);
  workUnavailable = false;
  await page.getByRole("button", { name: "Knowledge", exact: true }).click();
  const inactiveReads = telemetryReads;
  await page.waitForTimeout(10500);
  assert.equal(telemetryReads, inactiveReads, "inactive Signals cancels telemetry polling");
  await page.getByRole("button", { name: "Signals", exact: true }).click();
  await page.getByText("Deployment verified", { exact: true }).waitFor();
  await page.getByRole("button", { name: "Activity", exact: true }).click();
  const activityRail = page.getByRole("list", { name: "Signal activity" });
  await activityRail.getByText("Failed observation", { exact: true }).waitFor();
  for (const viewport of [{ width: 1280, height: 850 }, { width: 390, height: 844 }]) {
    await page.setViewportSize(viewport);
    for (const dark of [false, true]) {
      await page.locator("html").evaluate((element, dark) => element.classList.toggle("dark", dark), dark);
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true, "Signal activity fits the viewport");
      assert.equal(await activityRail.locator("time").first().getAttribute("datetime"), timestamp);
      if (process.env.ACTIVITY_SCREENSHOTS) {
        await mkdir(process.env.ACTIVITY_SCREENSHOTS, { recursive: true });
        await page.screenshot({ path: `${process.env.ACTIVITY_SCREENSHOTS}/signal-activity-${viewport.width}-${dark ? "dark" : "light"}.png`, animations: "disabled" });
      }
    }
  }
  await page.locator("html").evaluate(element => element.classList.remove("dark"));
  await page.setViewportSize({ width: 1280, height: 850 });
  await page.getByRole("button", { name: "View trace" }).click();
  await page.getByText("First token", { exact: true }).waitFor();

  await page.setViewportSize({ width: 390, height: 820 });
  await page.waitForFunction(() => document.querySelector('[data-panel-id="detail"]')?.getBoundingClientRect().width > 320);
  await page.getByRole("button", { name: "Close trace" }).click();
  await tabs.waitFor();
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  await page.setViewportSize({ width: 1280, height: 850 });
  await page.getByRole("combobox", { name: "Project", exact: true }).click();
  await page.getByRole("option", { name: "Empty project", exact: true }).click();
  await page.getByText("Telemetry isn’t configured for this project.", { exact: true }).waitFor();
  assert.equal(await page.getByRole("button", { name: "Open POST /jobs" }).count(), 0, "changing projects discards retained telemetry");
  assert.equal(new URLSearchParams(new URL(page.url()).hash.slice(1)).get("project"), "44444444-4444-4444-8444-444444444444", "the old Signals route cannot undo project selection");
  await tabs.getByRole("tab", { name: "Alerts", exact: true }).click();
  await page.getByText("Other project alert", { exact: true }).waitFor();
  assert.equal(await page.getByText("HTTP 503 on queue", { exact: true }).count(), 0, "Alerts follow the selected project");
  alertProjectsAvailable = false;
  await page.reload();
  await page.getByText("No projects available for alerts", { exact: true }).waitFor();
  assert.equal(await addAlert.isDisabled(), true);
  assert.equal(await addAlert.evaluate(element => { let opacity = 1; for (let node = element; node; node = node.parentElement) opacity *= Number(getComputedStyle(node).opacity); return opacity; }), 1, "A disabled plus keeps the shared bright treatment");
  assert.deepEqual(errors, []);
} finally {
  await browser.close();
  await server.close();
}
