// The incident page for product incidents, in the shape Signals 0.4.2 serves them
// (tests/product-incidents.json, marshalled by oss-signals 1badccb's own Incident type), beside
// metric incidents.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";
import { createServer } from "vite";

const [route, logs, empty] = JSON.parse(readFileSync(new URL("./product-incidents.json", import.meta.url), "utf8"));
const server = await createServer({ root: fileURLToPath(new URL("..", import.meta.url)), server: { host: "127.0.0.1", port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome", headless: true });
const page = await browser.newPage({ viewport: { width: 1280, height: 850 } });
page.setDefaultTimeout(10000);
page.setDefaultNavigationTimeout(60000);
const errors = [];
page.on("pageerror", error => errors.push(error.message));
const reply = (request, data) => request.fulfill({ contentType: "application/json", body: JSON.stringify(data) });
const projectId = "11111111-1111-4111-8111-111111111111";
const base = `/api/v1/organizations/org-1/projects/${projectId}/telemetry`;
const detailPanel = page.locator('[data-panel-id="detail"]');
const metric = {
  id: "metric-1", issue_id: "issue-metric-1", status: "open", opened_at: "2026-11-22T14:04:00Z", scope: "product", environment: "production", service: "api",
  evidence: { start: "2026-11-22T14:03:00Z", end: "2026-11-22T14:04:00Z", scope: "product", environment: "production", rule_id: "rule-1", name: "latency.p95", type: "gauge", unit: "ms", service: "api", aggregation: "avg", operator: "gt", threshold: 500, value: 900 },
};
// A platform fleet incident: Signals counts failures against a greater-than-or-equal rule.
const fleet = {
  id: "fleet-1", issue_id: "issue-fleet-1", status: "open", opened_at: "2026-11-22T14:04:00Z", scope: "platform", environment: "production", service: "tenant-manager",
  evidence: { start: "2026-11-22T14:03:00Z", end: "2026-11-22T14:04:00Z", scope: "platform", environment: "production", rule_id: "platform-fleet-errors", name: "hamster.platform.operations", type: "sum", unit: "1", service: "tenant-manager", aggregation: "sum", operator: "gte", threshold: 3, value: 3,
    fleet: { operation: "http_request", error_code: "internal", track: "general", releases: ["v1.2.3"], affected_installations: 2, reporting_installations: 7 } },
};
// Error logs whose record carries a route: recovery is still counted per exception type, not per route.
const logsWithRoute = { ...logs, id: "product-logs-route", issue_id: "issue-product-logs-route", service: "queue",
  evidence: { ...logs.evidence, service: "queue", product: { ...logs.evidence.product, route: "GET /jobs" } } };
const fallback = {
  id: "fallback", issue_id: "fallback-issue", summary: "Checkout failure",
  status: "open", service: "checkout", environment: "production",
};
const failureSummary = "The payment gateway stopped responding.";
const incidents = [route, logs, empty, metric, fleet, logsWithRoute];
// Why Start work started nothing, saved on each incident whose analysis recommended work.
const noStart = { [route.id]: "no_repository", [logs.id]: "capacity" };

await page.route("**/api/**", request => reply(request, []));
// Project Source opens only for a member who manages the project's repositories.
let canManageSource = true;
let fixWork;
await page.route("**/auth/session", request => reply(request, {
  user: { id: "owner", name: "Owner" }, csrfToken: "fixture", organizations: [{ id: "org-1", name: "Fixture" }],
  projects: [{ id: projectId, orgId: "org-1", name: "Studio", telemetryConfigured: true, canManageSource }],
}));
await page.route(url => url.pathname.startsWith(base), request => {
  const url = new URL(request.request().url());
  const path = url.pathname.slice(base.length);
  if (path === "" && url.searchParams.get("view") === "incidents") return reply(request, { items: incidents });
  if (path.endsWith("/work")) {
    if (fixWork && path === `/incidents/${route.id}/work`) return reply(request, fixWork);
    return reply(request, {
      thread_id: "thread-1", releases: [], no_start_reason: noStart[path.split("/")[2]] ?? null,
    });
  }
  const incident = incidents.find(item => path === `/incidents/${item.id}`);
  if (incident) return reply(request, incident);
  if (path.startsWith("/issues/")) {
    const summary = path === `/issues/${fallback.issue_id}` ? failureSummary : undefined;
    return reply(request, {
      issue: {}, finding: { id: "finding", summary },
      occurrences: [], incidents: [], investigations: [], resolutions: [],
    });
  }
  return reply(request, { items: [] });
});

try {
  await page.goto(`${server.resolvedUrls.local[0]}#signals&view=incidents`);
  const routeRow = page.getByRole("button", { name: "Open checkout: POST /orders/{id}", exact: true });
  await routeRow.waitFor();
  assert.equal(await routeRow.locator("strong").innerText(), "POST /orders/{id}");
  assert.equal(await routeRow.getByText("checkout · production", { exact: true }).isVisible(), true);
  for (const [service, target] of [["worker", "TimeoutError"], ["queue", "GET /jobs"]]) {
    const title = `${service}: ${target}`;
    const row = page.getByRole("button", { name: `Open ${title}`, exact: true });
    assert.equal(await row.locator("strong").innerText(), target);
    assert.equal(await row.getAttribute("title"), title);
    assert.equal(await row.getByText(`${service} · production`, { exact: true }).isVisible(), true);
  }
  await page.getByRole("button", { name: "Open checkout: POST /orders/{id}" }).click();
  const evidence = detailPanel.getByRole("region", { name: "Error evidence" });
  await evidence.getByText("4 of 40 requests failed (10%), at or above 5%", { exact: true }).waitFor();
  assert.equal(await evidence.getByText("PaymentDeclined · 3 errors", { exact: true }).count(), 1);
  assert.equal(await evidence.getByText("PaymentDeclined · 1 error", { exact: true }).count(), 1, "one exception type on two releases is two rows");
  assert.equal(await evidence.getByText("Unnamed error · 1 error", { exact: true }).count(), 1);
  assert.equal(await evidence.getByText("aaaaaaa", { exact: true }).count(), 1, "the revision shows as its short hash");
  assert.equal(await evidence.getByRole("button", { name: "View trace" }).count(), 1, "only the group with a trace offers one");
  assert.equal(await detailPanel.getByText("Metric evidence", { exact: true }).count(), 0, "a product incident has no metric card");
  assert.equal(await detailPanel.getByRole("link", { name: "View metric" }).count(), 0);
  await detailPanel.getByText("Recovery is recorded after enough successful observations on this route.", { exact: true }).waitFor();
  // A start held back for want of a repository shows once in Activity, with the way to Source.
  const activity = detailPanel.getByRole("region", { name: "Incident activity" });
  const sourceLink = detailPanel.getByRole("link", { name: "Source", exact: true });
  await sourceLink.waitFor();
  if (process.env.SIGNAL_OVERVIEW_SCREENSHOTS) {
    for (const [width, theme] of [[1280, "light"], [1280, "dark"], [390, "light"], [390, "dark"]]) {
      await page.setViewportSize({ width, height: 850 });
      await page.evaluate(dark => document.documentElement.classList.toggle("dark", dark), theme === "dark");
      await detailPanel.scrollIntoViewIfNeeded();
      await page.screenshot({
        path: `${process.env.SIGNAL_OVERVIEW_SCREENSHOTS}-${width}-${theme}.png`,
        animations: "disabled",
      });
    }
    await page.setViewportSize({ width: 1280, height: 850 });
    await page.evaluate(() => document.documentElement.classList.remove("dark"));
  }
  assert.ok(await evidence.evaluate((heading) => {
    const activity = document.querySelector('section[aria-label="Incident activity"]');
    return activity && (heading.compareDocumentPosition(activity) & Node.DOCUMENT_POSITION_FOLLOWING);
  }), "error evidence leads before activity");
  assert.equal(await detailPanel.getByText("No verified release recorded", { exact: true }).count(), 0);
  assert.equal(await evidence.getByText("Work did not start", { exact: true }).count(), 1);
  assert.equal(await sourceLink.getAttribute("href"), `#settings/projects/${projectId}/source`);
  assert.equal(await evidence.getByText("No repository was selected in Source.", { exact: true }).count(), 1);
  assert.equal(await evidence.getByRole("link", { name: "Source", exact: true }).count(), 1);
  await page.setViewportSize({ width: 1280, height: 850 });
  const [link, panel] = await Promise.all([sourceLink.boundingBox(), detailPanel.boundingBox()]);
  assert.ok(link.x + link.width <= panel.x + panel.width, `Source link ends at ${link.x + link.width}, past the panel's right edge at ${panel.x + panel.width}`);
  if (process.env.SIGNAL_INCIDENT_SCREENSHOTS) {
    for (const [width, theme] of [[1280, "light"], [1280, "dark"], [390, "light"], [390, "dark"]]) {
      await page.setViewportSize({ width, height: 850 });
      await page.evaluate(theme => document.documentElement.classList.toggle("dark", theme === "dark"), theme);
      await activity.scrollIntoViewIfNeeded();
      await page.screenshot({ path: `${process.env.SIGNAL_INCIDENT_SCREENSHOTS}/activity-${theme}-${width}.png`, animations: "disabled" });
    }
    await page.setViewportSize({ width: 1280, height: 850 });
    await page.evaluate(() => document.documentElement.classList.remove("dark"));
  }
  await evidence.getByRole("button", { name: "View trace" }).click();
  await page.waitForURL(/view=traces/);
  assert.match(page.url(), /0af7651916cd43dd8448eb211c80319c/);

  await page.goto(`${server.resolvedUrls.local[0]}#signals&view=incidents`);
  await page.getByRole("button", { name: "Open worker: TimeoutError" }).click();
  await detailPanel.getByText("3 error logs, at or above 1", { exact: true }).waitFor();
  await detailPanel.getByText("Signals kept only some of this minute’s error groups.", { exact: true }).waitFor();
  await detailPanel.getByText("Recovery is recorded after enough successful observations in the affected scope.", { exact: true }).waitFor();
  await detailPanel.getByText("Start work keeps at most 3 incidents’ work open at once. Work can be started from this incident’s thread.", { exact: true }).waitFor();

  await page.getByRole("button", { name: "Open mailer", exact: true }).click();
  await detailPanel.getByText("1 error log, at or above 1", { exact: true }).waitFor();
  assert.equal(await detailPanel.getByText("Work did not start", { exact: true }).count(), 0, "an incident that started work, or never would, says nothing");
  assert.equal(await detailPanel.getByText("Error groups", { exact: true }).count(), 0, "no groups, no group list");

  await page.getByRole("button", { name: "Open queue: GET /jobs", exact: true }).click();
  await detailPanel.getByText("Recovery is recorded after enough successful observations in the affected scope.", { exact: true }).waitFor();
  assert.equal(await detailPanel.getByText("Recovery is recorded after enough successful observations on this route.", { exact: true }).count(), 0, "only a route incident says on this route");

  await page.getByRole("button", { name: "Open latency.p95", exact: true }).click();
  await detailPanel.getByText("Metric evidence", { exact: true }).waitFor();
  await detailPanel.getByText("900 ms · Above threshold of 500 ms", { exact: true }).waitFor();

  await page.getByRole("button", { name: "Open hamster.platform.operations", exact: true }).click();
  await detailPanel.getByText(/· At or above threshold of 3\b/).waitFor();
  assert.deepEqual(errors, []);
  console.log("Product and metric incident pages passed.");

  // A reader who cannot open Project Source reads the same line without a link.
  canManageSource = false;
  await page.goto(`${server.resolvedUrls.local[0]}#signals&view=incidents`);
  await page.reload();
  await page.getByRole("button", { name: "Open checkout: POST /orders/{id}" }).click();
  await evidence.getByText("No repository was selected in Source.", { exact: true }).waitFor();
  assert.equal(await sourceLink.count(), 0);
  await evidence.getByRole("link", { name: "Open Thread", exact: true }).waitFor();
  assert.equal(await activity.getByText("Linked change merged", { exact: true }).count(), 0);

  fixWork = {
    thread_id: "thread-1", work_state: "completed", releases: [],
    shipping: { status: "verified", thread_id: "shipping-thread", commit: "a".repeat(40) },
    fix_merge_commit: "b".repeat(40),
  };
  await page.reload();
  await page.getByRole("button", { name: "Open checkout: POST /orders/{id}" }).click();
  await activity.getByRole("link", { name: "Open merge thread", exact: true }).waitFor();
  assert.equal(await activity.getByText("No verified release recorded", { exact: true }).count(), 0);
  if (process.env.SIGNAL_FIX_MERGE_SCREENSHOTS) {
    for (const [width, theme] of [[1280, "light"], [1280, "dark"], [390, "light"], [390, "dark"]]) {
      await page.setViewportSize({ width, height: 850 });
      await page.evaluate(dark => document.documentElement.classList.toggle("dark", dark), theme === "dark");
      await activity.scrollIntoViewIfNeeded();
      await page.screenshot({
        path: `${process.env.SIGNAL_FIX_MERGE_SCREENSHOTS}-${width}-${theme}.png`,
        animations: "disabled",
      });
    }
  }
  const fix = activity.getByRole("listitem").filter({ hasText: "Linked change merged" });
  assert.equal(await fix.count(), 1, "the incident shows the verified fix merge separately");
  await evidence.getByRole("link", { name: "Open Thread", exact: true }).waitFor();
  await evidence.getByText("Completed", { exact: true }).waitFor();
  assert.equal(await fix.getByText("b".repeat(40), { exact: true }).count(), 1);
  await activity.getByText("Merge that shipped the failing revision", { exact: true }).waitFor();
  await activity.getByText(/^Recovery is recorded after enough successful observations/).waitFor();
  assert.equal(await detailPanel.getByText("Open", { exact: true }).count(), 1);
  assert.equal(await activity.getByText("Recovery observed", { exact: true }).count(), 0);

  delete fixWork.shipping;
  delete fixWork.work_state;
  fixWork.no_start_reason = "blocked";
  fixWork.analysis_outcome = "unknown";
  fixWork.merge_verification_unavailable = true;
  fixWork.releases = [{
    stage: "deployed", build_id: "build-1", commit_sha: fixWork.fix_merge_commit, artifacts: [],
  }];
  await page.setViewportSize({ width: 1280, height: 850 });
  await page.reload();
  await page.getByRole("button", { name: "Open checkout: POST /orders/{id}" }).click();
  await detailPanel.getByText("Merge verification is temporarily unavailable.").waitFor();
  assert.equal(await activity.getByText("Merge verification is temporarily unavailable.").count(), 0);
  assert.equal(await detailPanel.getByRole("button", { name: "Retry", exact: true }).count(), 1);
  assert.equal(await activity.getByText("No verified merge thread", { exact: true }).count(), 0);
  await evidence.getByText("Work did not start", { exact: true }).waitFor();
  assert.equal(await evidence.locator("strong").filter({ hasText: "Work did not start" })
    .locator("xpath=..").innerText(), "Work did not start\n\nStart work could not run for this incident. A project admin can look at why.",
  "a reader who is not the recipient gets a neutral status, not a personal ask");
  assert.equal(await evidence.getByText(/Ask whoever/).count(), 0);
  assert.equal(await evidence.getByRole("link", { name: "Source", exact: true }).count(), 0, "a blocked reason does not link to Source");
  for (const row of await activity.getByRole("listitem").all()) {
    assert.notEqual((await row.innerText()).trim(), "", "an unknown analysis outcome leaves no empty row on the timeline");
  }
  await activity.getByText("Deployment verified", { exact: true }).waitFor();
  assert.equal(await activity.getByText("Release evidence", { exact: true }).count(), 1);
  assert.equal(await activity.locator("details[open]").count(), 0);
  assert.equal(await fix.count(), 1);
  delete fixWork.merge_verification_unavailable;
  delete fixWork.analysis_outcome;
  fixWork.shipping = { status: "unknown" };
  await detailPanel.getByRole("button", { name: "Retry", exact: true }).click();
  await detailPanel.getByText("Merge verification is temporarily unavailable.").waitFor({ state: "hidden" });

  fixWork.shipping = { status: "verified", commit: fixWork.fix_merge_commit, thread_id: fixWork.thread_id };
  fixWork.work_state = "running";
  delete fixWork.no_start_reason;
  await page.reload();
  await page.getByRole("button", { name: "Open checkout: POST /orders/{id}" }).click();
  await activity.getByText("Merge that shipped the failing revision", { exact: true }).waitFor();
  await evidence.getByText("Running", { exact: true }).waitFor();
  assert.equal(await fix.count(), 1, "a recurrence can be running the linked change");
  assert.equal(await detailPanel.getByText("Open", { exact: true }).count(), 1);
  assert.equal(await activity.getByText("Recovery observed", { exact: true }).count(), 0);

  incidents.push(fallback);
  await page.reload();
  await page.getByRole("button", { name: "Open Checkout failure", exact: true }).click();
  const summary = detailPanel.getByText(failureSummary, { exact: true });
  const openThread = detailPanel.getByRole("link", { name: "Open Thread", exact: true });
  await summary.waitFor();
  await openThread.waitFor();
  const actionNode = await openThread.elementHandle();
  const summaryLeads = await summary.evaluate((failure, action) => {
    const position = failure.compareDocumentPosition(action);
    return Boolean(position & Node.DOCUMENT_POSITION_FOLLOWING);
  }, actionNode);
  assert.ok(summaryLeads, "without structured evidence, the failure summary leads the work action");
  console.log("The fallback failure summary leads before the linked work action.");

  assert.deepEqual(errors, []);
  console.log("Verified fix merge appears separately and leaves the incident open.");
  console.log("Incident overview leads with evidence and shows only available actions and proof.");
} finally {
  await browser.close();
  await server.close();
}
