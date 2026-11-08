import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";
import { createServer } from "vite";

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
const trace = { trace_id: traceId, span_id: spanId, timestamp, operation: "POST /jobs", service: "queue", status: "error", duration_ms: 250, scope, environment };
const incident = { id: "incident-1", issue_id: "issue-1", status: "open", opened_at: timestamp, summary: "Queue errors", scope, environment };
const suggestion = { id: "suggestion-1", kind: "metric", title: "Investigate queue latency", status: "suggested", summary: "p95 increased in QA." };
let proposal;
const traceRequests = [];
const metricRequests = [];
const base = "/api/v1/organizations/org-1/projects/project-1/telemetry";
let releaseRead = false;

await page.route("**/api/**", route => reply(route, []));
await page.route("**/auth/session", route => reply(route, {
  user: { id: "owner", name: "Owner" }, csrfToken: "fixture",
  organizations: [{ id: "org-1", name: "Fixture" }],
  projects: [{ id: "project-1", orgId: "org-1", name: "Studio", backendProjectId: "bound-project" }],
}));
await page.route(url => url.pathname.startsWith(base), async route => {
  const url = new URL(route.request().url());
  const params = Object.fromEntries(url.searchParams);
  const path = url.pathname.slice(base.length);
  switch (path) {
    case "/sources": return reply(route, { items: [{ scope, environment }] });
    case "/traces":
      traceRequests.push(params);
      if (params.q === "slow") return;
      if (params.cursor) {
        assert.equal(params.cursor, "trace-page-2");
        assert.equal(params.q, traceId);
        return reply(route, { items: [{ ...trace, trace_id: "a".repeat(32), operation: "GET /status" }] });
      }
      return reply(route, { items: [trace], next_cursor: params.q === traceId ? "trace-page-2" : null });
    case `/traces/${traceId}`:
      assert.equal(params.scope, scope);
      assert.equal(params.environment, environment);
      return reply(route, { trace_id: traceId, spans: [
        trace, { ...trace, operation: "Generate response", span_id: childId, parent_span_id: spanId, attributes: { "inference.first_token_ms": "20", "gen_ai.request.model": "model-a" } },
      ] });
    case "/metrics":
      return reply(route, { items: [{ name: "queue.latency", type: "exponential_histogram", unit: "ms", description: "Queue latency" }] });
    case "/metrics/series":
      metricRequests.push(params);
      return reply(route, { step_seconds: 60, attributes: [{ name: "region", values: ["west", "east"] }],
        series: [{ label: "queue", points: [
          { timestamp: new Date(Date.parse(params.start) + 60000).toISOString(), value: 0 },
          { timestamp: new Date(Date.parse(params.start) + 120000).toISOString(), value: null },
          { timestamp: new Date(Date.parse(params.start) + 180000).toISOString(), value: 35 },
        ] }] });
    case "/investigate": {
      const input = route.request().postDataJSON();
      assert.equal(input.kind, "metric");
      assert.equal(input.evidence.group_by, "service.name");
      assert.equal(input.evidence.aggregation, "p99");
      assert.equal(route.request().headers()["x-studio-csrf"], "fixture");
      proposal = suggestion;
      return reply(route, suggestion);
    }
    case "/suggestions": return reply(route, { items: proposal ? [proposal] : [] });
    case "/suggestions/suggestion-1/start":
      assert.match(route.request().postDataJSON().operationId, /^[a-f0-9-]{36}$/);
      proposal = { ...suggestion, status: "started", thread_id: "thread-1" };
      return reply(route, proposal);
    case "/incidents/incident-1": return reply(route, incident);
    case "/incidents/incident-1/work":
      releaseRead = true;
      return reply(route, { thread_id: "thread-1", releases: [{ build_id: "build-1", commit_sha: "f".repeat(40), stage: "deployed", artifacts: [{ name: "package", sha256: "e".repeat(64) }] }] });
    case "/issues/issue-1":
      return reply(route, { issue: { id: "issue-1", summary: "Queue errors", scope, environment }, finding: { id: "finding-1" },
        occurrences: [{ failed: true, observed_at: timestamp, source_ref: `clickstack:source:trace:${traceId}:span:${childId}` }],
        incidents: [incident], investigations: [], resolutions: [] });
    case "": return reply(route, { items: params.view === "incidents" ? [incident] : [] });
    default: throw new Error(`Unexpected telemetry route ${path}`);
  }
});

try {
  await page.goto(`${origin}#signals`);
  const tabs = page.getByRole("tablist", { name: "Signals views" });
  await tabs.waitFor();
  assert.deepEqual(await tabs.getByRole("tab").allTextContents(), ["Traces", "Metrics", "Incidents"]);
  await page.getByRole("button", { name: "Open POST /jobs" }).waitFor();
  const first = traceRequests.at(-1);
  assert.equal(Date.parse(first.end) - Date.parse(first.start), 3600000);

  const search = page.getByRole("textbox", { name: "Search traces" });
  const slow = page.waitForRequest(request => new URL(request.url()).searchParams.get("q") === "slow");
  await search.fill("slow");
  await slow;
  const cancelled = page.waitForEvent("requestfailed", request => new URL(request.url()).searchParams.get("q") === "slow");
  await search.fill(traceId);
  await cancelled;
  await page.getByRole("button", { name: "Load more" }).click();
  await page.getByRole("button", { name: "Open GET /status" }).waitFor();
  await page.getByRole("button", { name: "Open POST /jobs" }).click();
  await page.getByRole("button", { name: /Generate response/ }).click();
  await page.getByText("First token", { exact: true }).waitFor();
  assert.ok(new URLSearchParams(new URL(page.url()).hash.slice(1)).get("span").includes(childId));
  await page.reload();
  await page.getByText("First token", { exact: true }).waitFor();

  await tabs.getByRole("tab", { name: "Metrics" }).click();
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
  await page.getByRole("button", { name: "Investigate", exact: true }).click();
  await page.getByRole("button", { name: "Start Thread", exact: true }).click();
  await page.getByRole("link", { name: "Open Thread" }).waitFor();

  await tabs.getByRole("tab", { name: "Incidents" }).click();
  await page.getByRole("button", { name: "Open Queue errors" }).click();
  await page.getByText("Deployment verified", { exact: true }).waitFor();
  assert.equal(releaseRead, true);
  await page.getByRole("button", { name: "Close incident", exact: true }).waitFor();
  assert.equal(await page.getByText("Recovery observed", { exact: true }).count(), 0);
  await page.getByRole("button", { name: "History", exact: true }).click();
  await page.getByRole("button", { name: "View trace" }).click();
  await page.getByText("First token", { exact: true }).waitFor();

  await page.setViewportSize({ width: 390, height: 820 });
  await page.waitForFunction(() => document.querySelector('[data-panel-id="detail"]')?.getBoundingClientRect().width > 320);
  await page.getByRole("button", { name: "Close trace" }).click();
  await tabs.waitFor();
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  assert.deepEqual(errors, []);
} finally {
  await browser.close();
  await server.close();
}
