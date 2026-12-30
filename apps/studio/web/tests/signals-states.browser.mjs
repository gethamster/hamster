import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";
import { createServer } from "vite";

const root = fileURLToPath(new URL("..", import.meta.url));
const server = await createServer({ root, server: { host: "127.0.0.1", port: 0 } });
await server.listen();
const browser = await chromium.launch({ channel: "chrome", headless: true, args: ["--headless=new"] });
const origin = server.resolvedUrls.local[0];
const project = "11111111-1111-4111-8111-111111111111";
const base = `/api/v1/organizations/org-1/projects/${project}/telemetry`;
const traceId = "1".repeat(32);
const now = Date.parse("2026-12-21T08:00:00Z");
const minute = 60_000;
const hour = 60 * minute;
const timestamp = new Date(now - minute).toISOString();
const labels = { traces: "Traces", metrics: "Metrics", errors: "Errors" };
const entries = {
  traces: { trace_id: traceId, span_id: "2".repeat(16), operation: "POST /jobs", service: "queue", status: "error", duration_ms: 250, timestamp, scope: "product", environment: "qa" },
  metrics: { name: "queue.latency", type: "gauge", unit: "ms" },
  errors: { event_id: "error-1", component: "queue", message: "Could not renew lease", count: 2, first_seen: timestamp, last_seen: timestamp },
};
const incidents = [
  { id: "open", status: "open", opened_at: timestamp, summary: "Queue errors" },
  { id: "recovered", status: "recovered", opened_at: timestamp, recovered_at: timestamp, summary: "Queue recovered" },
];
const body = (route, data, status = 200) => route.fulfill({ status, json: data });
const captureDir = process.env.SIGNALS_STATE_SCREENSHOTS;
const pageErrors = [];

async function fixture(width, options) {
  const page = await browser.newPage({ viewport: { width, height: 850 }, colorScheme: "dark" });
  page.setDefaultTimeout(10000);
  page.on("pageerror", error => pageErrors.push(error));
  if (options.advanceClock) await page.clock.install({ time: now });
  else await page.clock.setFixedTime(now);
  await page.route("**/api/**", route => body(route, []));
  await page.route("**/auth/session", route => body(route, {
    user: { id: "viewer", name: "Viewer" }, csrfToken: "fixture",
    organizations: [{ id: "org-1", name: "Fixture" }],
    projects: [{ id: project, orgId: "org-1", name: "Studio", telemetryConfigured: options.configured !== false, canManageAccess: options.manager === true }],
  }));
  await page.route(url => url.pathname.startsWith(base), route => {
    const url = new URL(route.request().url());
    const path = url.pathname.slice(base.length + 1);
    if (!path) return body(route, { items: incidents });
    if (path === "sources") return body(route, { items: [{ scope: "product", environment: "qa" }] });
    if (path === `traces/${traceId}/errors`) return (options.traceErrors ?? (() => body(route, { available: true, items: [] })))(route, url.searchParams);
    if (path === `traces/${traceId}`) return body(route, { spans: options.spans ?? [entries.traces] });
    if (path.startsWith("incidents/")) return body(route, { releases: [] });
    if (path.startsWith("issues/")) return body(route, { finding: { summary: "Queue errors" }, occurrences: [], incidents: [], investigations: [], resolutions: [] });
    return options.list(route, path, url.searchParams);
  });
  return page;
}

async function capture(page, name) {
  if (captureDir) await page.screenshot({ path: `${captureDir}/${name}-${page.viewportSize().width}-dark.png`, animations: "disabled" });
}

async function movingWindow(width, view, range) {
  const future = now + minute;
  const ends = [];
  let retrying = false;
  const page = await fixture(width, {
    list(route, path, params) {
      if (path !== view) return body(route, { items: [] });
      const end = Date.parse(params.get("end"));
      ends.push({ start: Date.parse(params.get("start")), end });
      if (!retrying) return body(route, { error: "Signals could not load." }, 500);
      return body(route, { items: end >= future ? [entries[view]] : [] });
    },
  });
  try {
    await page.goto(`${origin}#signals&view=${view}`);
    await page.getByText("Signals could not load.", { exact: true }).waitFor();
    if (range !== 1) {
      await page.getByRole("combobox", { name: "Time range" }).click();
      await page.getByRole("option", { name: "Last 24 hours" }).click();
      await page.getByText("Signals could not load.", { exact: true }).waitFor();
    }
    await page.clock.setFixedTime(future);
    retrying = true;
    await page.getByRole("button", { name: "Retry", exact: true }).click();
    await page.locator('.signals-results[aria-busy="false"]').waitFor();
    await page.getByRole("table", { name: labels[view], exact: true }).waitFor();
    await capture(page, `relative-${view}-${range}`);
    assert.deepEqual(ends.at(-1), { start: future - range * hour, end: future });
  } finally { await page.close(); }
}

async function metricEvidence(width) {
  const bounds = { start: new Date(now - hour).toISOString(), end: new Date(now).toISOString() };
  const requests = [];
  let retrying = false;
  const page = await fixture(width, {
    list(route, path, params) {
      if (path !== "metrics/series") return body(route, { items: [entries.metrics] });
      requests.push({ start: params.get("start"), end: params.get("end") });
      return retrying ? body(route, { series: [], attributes: [] }) : body(route, { error: "Series could not load." }, 500);
    },
  });
  try {
    const signal = JSON.stringify(["queue.latency", "gauge", "ms"]);
    const hash = new URLSearchParams({ signals: "", view: "metrics", signal, ...bounds });
    await page.goto(`${origin}#${hash}`);
    const detail = page.getByRole("region", { name: "Metric details" });
    await detail.getByText("Series could not load.", { exact: true }).waitFor();
    await page.clock.setFixedTime(now + hour);
    retrying = true;
    await detail.getByRole("button", { name: "Retry", exact: true }).click();
    await detail.getByText("No samples for this selection.", { exact: true }).waitFor();
    assert.ok(requests.length >= 2);
    assert.deepEqual(requests, requests.map(() => bounds), "An evidence link keeps its absolute time bounds on retry");
  } finally { await page.close(); }
}

async function emptyPage(width, view, lastPage, outcome = "empty") {
  let failed = false;
  const reads = [];
  const page = await fixture(width, {
    async list(route, path, params) {
      const cursor = params.get("cursor");
      reads.push({ cursor, start: params.get("start"), end: params.get("end") });
      const pageNumber = Number(cursor ?? 1);
      const items = view === "errors" && !cursor ? [entries.errors]
        : cursor && outcome === "match" ? [entries[view]] : [];
      if (cursor === "2") await page.clock.setFixedTime(now + minute);
      if (cursor && outcome === "failure" && !failed) {
        failed = true;
        return body(route, { error: "More results could not load." }, 500);
      }
      return body(route, { items, next_cursor: pageNumber < lastPage ? String(pageNumber + 1) : null });
    },
  });
  try {
    await page.goto(`${origin}#signals&view=${view}`);
    if (view === "errors") {
      await page.getByRole("table", { name: "Errors", exact: true }).waitFor();
      await page.getByRole("textbox", { name: "Search errors" }).fill(outcome === "match" ? "renew lease" : "no match");
    }
    const more = page.getByRole("button", { name: "Load more", exact: true });
    const emptyMessage = view === "errors"
      ? "No matching errors. For app failures, check Traces or Incidents."
      : `No ${view} in this time range.`;
    const empty = page.getByText(emptyMessage, { exact: true });
    if (outcome === "failure") {
      const retry = page.getByRole("button", { name: "Retry", exact: true });
      await retry.waitFor();
      assert.deepEqual(reads.filter(read => read.cursor).map(read => read.cursor), ["2"]);
      await retry.click();
    }
    if (outcome === "match") {
      await page.getByRole("table", { name: labels[view], exact: true }).waitFor();
      assert.deepEqual(reads.filter(read => read.cursor).map(read => read.cursor), ["2"]);
      await more.waitFor();
      return;
    }
    if (lastPage > 4) {
      await more.waitFor();
      assert.equal(await empty.count(), 0, "A remaining page rules out a final empty state");
      assert.equal(await page.locator('.signals-results [data-slot="empty-description"]').count(), 0);
      const automatic = reads.filter(read => read.cursor).map(read => read.cursor);
      assert.deepEqual(automatic, ["2", "3", "4"], "At most three pages load without a click");
      await capture(page, `empty-page-${view}`);
      await more.click();
    }
    await empty.waitFor();
    assert.equal(await more.count(), 0);
    const first = reads.find(read => !read.cursor);
    const continuations = reads.filter(read => read.cursor);
    assert.deepEqual(continuations.map(read => read.cursor), outcome === "failure" ? ["2", "2"] : lastPage === 2 ? ["2"] : ["2", "3", "4", "5"]);
    for (const { start, end } of continuations) {
      assert.deepEqual({ start, end }, { start: first.start, end: first.end });
    }
  } finally { await page.close(); }
}

async function emptyErrorsLinks(width) {
  const page = await fixture(width, { list: route => body(route, { items: [] }) });
  try {
    await page.goto(`${origin}#signals&view=errors`);
    const empty = page.locator('.signals-results [data-slot="empty-description"]');
    const sentence = page.getByText("No errors in this time range. For app failures, check Traces or Incidents.", { exact: true });
    for (const name of ["Traces", "Incidents"]) {
      await sentence.waitFor();
      await empty.getByRole("link", { name, exact: true }).click();
      await page.getByRole("tab", { name, exact: true, selected: true }).waitFor();
      await page.goBack();
      await page.getByRole("tab", { name: "Errors", exact: true, selected: true }).waitFor();
    }
  } finally { await page.close(); }
}

async function filteredPage(width) {
  const reads = [];
  const page = await fixture(width, { list(route, path, params) { reads.push(Object.fromEntries(params)); return body(route, { items: [] }); } });
  await page.goto(`${origin}#signals&view=traces`);
  const timeRange = page.getByRole("combobox", { name: "Time range", exact: true });
  return { page, reads, timeRange,
    says: text => page.locator('.signals-results [data-slot="empty-description"]').getByText(text, { exact: true }).waitFor(),
    range: async name => { await timeRange.click(); await page.getByRole("option", { name, exact: true }).click(); },
    filters: page.getByRole("button", { name: "Filters", exact: true }),
    search: page.getByRole("textbox", { name: "Search traces", exact: true }),
    service: page.getByRole("textbox", { name: "Service", exact: true }),
    status: page.getByRole("group", { name: "Status", exact: true }) };
}

async function emptyWords(width) {
  const { page, reads, says, filters, search, service, status } = await filteredPage(width);
  try {
    await says("No traces in this time range.");
    await search.fill("queue");
    await says("No matching traces.");
    await search.fill("");
    await filters.click();
    assert.equal(await service.getAttribute("placeholder"), "Full service name");
    await service.fill("   ");
    await page.waitForTimeout(400);
    await says("No traces in this time range.");
    await service.fill("stud");
    await says("No matching traces. Service matches full names only.");
    await status.getByRole("button", { name: "No status", exact: true }).click();
    await says("No matching traces.");
    assert.deepEqual([reads.at(-1).service, reads.at(-1).status], ["stud", "unset"]);
    await page.keyboard.press("Escape");
    await page.getByRole("tab", { name: "Incidents", exact: true }).click();
    await filters.click();
    assert.equal(await service.getAttribute("placeholder"), null, "Incidents match part of a service name");
    await says("No matching incidents.");
    const applied = page.locator(".list-panel-toolbar").getByRole("combobox", { name: "Service", exact: true });
    await service.fill("zebra");
    assert.equal(await applied.innerText(), "Service: zebra", "Incidents filter as the service is typed, and the set filter keeps up");
    await service.fill("");
    assert.equal(await applied.count(), 0, "Emptying the service takes its set filter away at once");
  } finally { await page.close(); }
}

async function keepPagedErrorOpen(width) {
  let reads = 0;
  const page = await fixture(width, {
    advanceClock: true,
    list(route, path, params) {
      reads++;
      return params.has("cursor") ? body(route, { items: [entries.errors] })
        : body(route, { items: [{ ...entries.errors, event_id: "error-first", message: "First page error" }], next_cursor: "page-2" });
    },
  });
  try {
    await page.goto(`${origin}#signals&view=errors`);
    await page.getByRole("button", { name: "Load more", exact: true }).click();
    await page.getByRole("button", { name: "Open Could not renew lease", exact: true }).click();
    const detail = page.getByRole("region", { name: "Error details" });
    await detail.waitFor();
    const initialReads = reads;
    await page.clock.runFor(2 * minute);
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(resolve)));
    assert.equal(reads, initialReads, "An idle view does not reload the first page");
    assert.equal(await detail.isVisible(), true, "An open detail from page two stays open");
    await page.evaluate(() => {
      Object.defineProperty(document, "visibilityState", { configurable: true, value: "hidden" });
      window.dispatchEvent(new Event("visibilitychange"));
      Object.defineProperty(document, "visibilityState", { configurable: true, value: "visible" });
      window.dispatchEvent(new Event("visibilitychange"));
    });
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(resolve)));
    await capture(page, "paged-error-focus");
    assert.equal(reads, initialReads, "Returning to the tab keeps the loaded pages");
    assert.equal(await detail.isVisible(), true, "The error detail survives a focus change");
  } finally { await page.close(); }
}

async function errorRetry(width) {
  let reads = 0;
  let retrying = false;
  const page = await fixture(width, {
    list(route) {
      reads++;
      return retrying ? body(route, { items: [] }) : body(route, { error: "Errors could not load." }, 500);
    },
  });
  try {
    await page.goto(`${origin}#signals&view=errors&signal=error-1`);
    const detail = page.locator('[data-panel-id="detail"]');
    const retry = detail.getByRole("button", { name: "Retry", exact: true });
    await retry.waitFor();
    await capture(page, "error-retry");
    const message = await detail.getByRole("alert").innerText();
    const initialReads = reads;
    retrying = true;
    await retry.click();
    assert.match(message, /Errors could not load/);
    await detail.getByText("Error not in these results.", { exact: true }).waitFor();
    assert.equal(reads, initialReads + 1, "Retry reloads the Error list even when the list pane is hidden");
    assert.equal(await retry.count(), 0, "A successful read without the row is not a read failure");
    await capture(page, "error-missing");
    const showList = detail.getByRole("button", { name: "Show list", exact: true });
    if (width === 1280) {
      assert.equal(await showList.count(), 0, "The desktop list is already visible");
    } else {
      await showList.click();
      await page.getByRole("heading", { name: "Signals", exact: true }).waitFor();
      assert.equal(await detail.isVisible(), false, "Show list returns to Errors without changing filters");
    }
  } finally { await page.close(); }
}

async function errorContinuation(width, outcome) {
  const cursors = [];
  const unrelated = { ...entries.errors, event_id: "other-error", message: "An unrelated error" };
  let failed = false;
  let finishPage;
  const pageHeld = new Promise(resolve => { finishPage = resolve; });
  const page = await fixture(width, {
    async list(route, path, params) {
      if (path !== "errors") return body(route, { items: [] });
      const cursor = params.get("cursor");
      if (cursor) cursors.push(cursor);
      if (!cursor) return body(route, { items: [unrelated], next_cursor: "2" });
      if (outcome === "retry" && !failed) {
        failed = true;
        return body(route, { error: "More results could not load." }, 500);
      }
      if (outcome === "match") return body(route, { items: [entries.errors] });
      if (outcome === "retry" || cursor === "5") {
        await pageHeld;
        return body(route, { items: outcome === "retry" ? [entries.errors] : [] });
      }
      return body(route, { items: [unrelated], next_cursor: String(Number(cursor) + 1) });
    },
  });
  try {
    await page.goto(`${origin}#signals&view=errors&signal=error-1`);
    const detail = page.locator('[data-panel-id="detail"]');
    const opened = detail.getByRole("region", { name: "Error details" });
    if (outcome === "match") {
      await opened.getByRole("heading", { name: "Could not renew lease", exact: true }).waitFor();
      assert.deepEqual(cursors, ["2"], "A deep link looks past unrelated errors without a click");
      await capture(page, "error-continuation-match");
      return;
    }

    const actionName = outcome === "retry" ? "Retry" : "Load more";
    const action = detail.getByRole("button", { name: actionName, exact: true });
    const missing = detail.getByText("Error not in these results.", { exact: true });
    await action.waitFor();
    assert.equal(await page.getByRole("button", { name: actionName, exact: true }).count(), 1);
    assert.equal(await missing.count(), 0, "The selected error might still be in the remaining results");
    const initialCursors = outcome === "retry" ? ["2"] : ["2", "3", "4"];
    assert.deepEqual(cursors, initialCursors);
    await capture(page, `error-continuation-${outcome}`);
    await action.focus();
    await page.keyboard.press("Enter");
    const busy = detail.getByRole("button", { name: "Loading…", exact: true });
    await busy.waitFor();
    assert.equal(await busy.evaluate(button => button === document.activeElement), true);
    finishPage();

    const focused = outcome === "retry" ? opened : detail.getByRole("button", { name: "Close signal" });
    await (outcome === "retry" ? opened : missing).waitFor();
    assert.equal(await focused.evaluate(element => element === document.activeElement), true);
    assert.deepEqual(cursors, [...initialCursors, outcome === "retry" ? "2" : "5"]);
    assert.equal(new URLSearchParams(new URL(page.url()).hash.slice(1)).get("signal"), "error-1");
  } finally {
    finishPage();
    await page.close();
  }
}

async function searchWithErrorOpen(width) {
  const matches = { ...entries.errors, event_id: "error-2", message: "Billing timeout" };
  const cursors = [];
  const page = await fixture(width, {
    list(route, path, params) {
      if (path !== "errors") return body(route, { items: [] });
      const cursor = params.get("cursor");
      if (cursor) cursors.push(cursor);
      return body(route, cursor ? { items: [matches] } : { items: [entries.errors], next_cursor: "2" });
    },
  });
  try {
    await page.goto(`${origin}#signals&view=errors&signal=error-1`);
    const opened = page.getByRole("region", { name: "Error details" });
    const selected = opened.getByRole("heading", { name: "Could not renew lease", exact: true });
    await selected.waitFor();
    assert.deepEqual(cursors, []);
    await page.getByRole("textbox", { name: "Search errors" }).fill("timeout");
    const result = page.getByRole("row", { name: /Billing timeout/ });
    const more = page.getByRole("button", { name: "Load more", exact: true });
    await page.getByRole("row", { name: /Could not renew lease/ }).waitFor({ state: "hidden" });
    await result.or(more).waitFor();
    await capture(page, "search-with-error-open");
    assert.equal(await result.isVisible(), true, "Searching keeps looking after the selected error is loaded");
    assert.deepEqual(cursors, ["2"]);
    assert.equal(await selected.isVisible(), true, "The error detail stays open while searching");
  } finally { await page.close(); }
}

async function traceErrors(width) {
  const error = { error_type: "StorageError", message: "Could not store <b>the</b> file", stacktrace: Array.from({ length: 40 }, (_, line) => `    at step${line} (/app/${"long-".repeat(20)}file.js:${line}:1)`).join("\n"), cut: false };
  const open = async (options, name, check) => {
    const reads = [];
    const page = await fixture(width, { list: route => body(route, { items: [] }), ...options, traceErrors: (route, params) => {
      reads.push(Object.fromEntries(params));
      return options.answer(route);
    } });
    try {
      const hash = new URLSearchParams({ signals: "", view: "traces", signal: traceId, scope: "product", environment: "qa",
        start: new Date(now - hour).toISOString(), end: new Date(now).toISOString(), ...options.hash });
      await page.goto(`${origin}#${hash}`);
      const detail = page.getByRole("region", { name: "Trace details" });
      await detail.getByText(options.spans?.length === 0 ? "No spans found in this time range." : "Span ID", { exact: true }).waitFor();
      await check(detail, page, reads);
      await capture(page, `trace-errors-${name}`);
    } finally { await page.close(); }
  };
  const answer = data => route => body(route, { available: true, items: [], truncated: false, ...data });
  const healthy = [{ ...entries.traces, status: "ok" }];
  const says = text => detail => detail.getByRole("region", { name: "Error", exact: true }).getByText(text, { exact: true }).waitFor();
  const silent = expected => async (detail, page, reads) => {
    await page.waitForTimeout(100);
    assert.equal(await detail.getByRole("heading", { name: /^Errors?$/ }).count(), 0);
    assert.equal(reads.length > 0, expected);
  };
  await open({ answer: answer({ items: [error] }) }, "text", async (detail, page, reads) => {
    await says(error.message)(detail);
    const stack = detail.getByRole("region", { name: "Stack", exact: true });
    assert.equal(await stack.textContent(), error.stacktrace);
    await detail.getByRole("button", { name: "Copy", exact: true }).focus();
    await page.keyboard.press("Tab");
    assert.equal(await stack.evaluate(element => element === document.activeElement && element.scrollHeight > element.clientHeight), true);
    const opened = reads.length;
    await page.clock.setFixedTime(now + minute);
    await page.evaluate(() => { window.dispatchEvent(new Event("visibilitychange")); });
    await page.waitForTimeout(100);
    assert.equal(reads.length, opened, "Window focus does not read the errors again");
    assert.equal(reads[0].environment, "qa");
  });
  await open({ answer: answer({ items: [{ ...error, message: "", stacktrace: "", cut: true }] }) }, "too-long", says("The error text was too long to show."));
  await open({ answer: answer({ items: [error, { ...error, error_type: "Other" }], truncated: true }) }, "several", async detail => {
    await detail.getByRole("region", { name: "Stack 2", exact: true }).waitFor();
    await detail.getByText("More errors were recorded in this trace.", { exact: true }).waitFor();
  });
  await open({ answer: answer({}) }, "no-text", says("The app sent no message or stack for this error."));
  await open({ answer: answer({ available: false }) }, "older", says("Error details are not available on this installation yet."));
  await open({ answer: answer({ available: false }), spans: healthy }, "older-healthy", silent(true));
  await open({ answer: answer({}), spans: healthy }, "healthy", silent(true));
  await open({ answer: answer({ items: [error] }), spans: [] }, "log-only", says(error.message));
  const platform = [{ ...entries.traces, scope: "system" }];
  await open({ answer: answer({ items: [error] }), spans: platform, hash: { scope: "system" } }, "platform", silent(false));
  await open({ answer: answer({ items: [error] }), spans: platform, hash: { scope: "" } }, "platform-unscoped", silent(false));
  // Text that comes after the spans are on screen does not move them.
  for (const [items, line] of [[[error], "StorageError"], [[], "No errors were recorded in this trace."]]) {
    let send;
    const held = new Promise(resolve => { send = resolve; });
    await open({ spans: healthy, answer: async route => { await held; await answer({ items })(route); } }, `late-${items.length}`, async detail => {
      const top = () => detail.getByRole("heading", { name: "Spans", exact: true }).evaluate(element => element.getBoundingClientRect().top);
      await says("Loading error details…")(detail);
      const before = await top();
      send();
      await says(line)(detail);
      assert.equal(await top(), before, "Late error text does not move the spans");
      if (!items.length) return;
      await detail.getByRole("button", { name: "Show", exact: true }).click();
      await says(error.message)(detail);
    });
  }
  let down = true;
  await open({ spans: healthy, answer: route => down ? body(route, { error: "Signals couldn't load telemetry." }, 503) : answer({ items: [error] })(route) }, "retry", async detail => {
    await detail.getByRole("alert").getByText("Error details could not be loaded.", { exact: true }).waitFor();
    down = false;
    await detail.getByRole("button", { name: "Retry", exact: true }).click();
    await says(error.message)(detail);
  });
}

async function incidentClose(width, manager, status) {
  const page = await fixture(width, { manager });
  try {
    await page.goto(`${origin}#signals&view=incidents&signal=${status}`);
    await page.getByRole("heading", { name: status === "open" ? "Queue errors" : "Queue recovered", exact: true }).waitFor();
    if (!manager && status === "open") await capture(page, "incident-close-access");
    assert.equal(await page.getByRole("button", { name: "Close incident", exact: true }).count(), manager && status === "open" ? 1 : 0);
  } finally { await page.close(); }
}

async function investigateOff(width, view) {
  const signal = view === "traces" ? traceId : JSON.stringify([entries.metrics.name, entries.metrics.type, entries.metrics.unit]);
  let handoff = { on: false, canManage: false };
  let unreadable = false;
  const page = await fixture(width, { manager: true, list: (route, path) => body(route, path === "metrics/series"
    ? { step_seconds: 60, attributes: [], series: [{ label: "queue", points: [{ timestamp, value: 35 }] }] } : { items: [] }) });
  await page.route(`**${base}/handoff`, route => {
    if (route.request().method() === "PUT") handoff = { on: true, operator: false, canManage: true, active: true, stopped: null,
      startWork: false, canStartWork: true, repository: true, turnedOnBy: { id: "viewer", name: "Viewer", at: timestamp } };
    return unreadable ? body(route, { error: "Signals is unavailable." }, 503) : body(route, handoff);
  });
  try {
    await page.goto(`${origin}#${new URLSearchParams({ signals: "", view, signal })}`);
    const detail = page.locator('[data-panel-id="detail"]');
    const investigate = detail.getByRole("button", { name: "Investigate", exact: true });
    await detail.getByText("Investigate is off for this project. A member who manages this project’s access can turn on “Analyze new incidents” in Telemetry settings.", { exact: true }).waitFor();
    assert.equal(await investigate.count(), 0, "Investigate is not offered while it cannot run");
    handoff = { on: false, canManage: true };
    await page.reload();
    await detail.getByText("Investigate is off for this project. Turn on “Analyze new incidents” in Telemetry settings.", { exact: true }).waitFor();
    await detail.getByRole("link", { name: "Telemetry settings", exact: true }).click();
    await page.getByRole("switch", { name: "Analyze new incidents", exact: true }).click();
    await page.getByText("Running as you.", { exact: true }).waitFor();
    await page.goBack();
    await investigate.click({ trial: true });
    const stopped = { on: true, operator: false, active: false, startWork: false, canStartWork: false, repository: true, turnedOnBy: { id: "other", name: "Other", at: timestamp } };
    for (const [state, says] of [
      [{ ...stopped, canManage: true, stopped: "connection" }, "If you can create work and run agents here, press Restart beside “Analyze new incidents” in Telemetry settings."],
      [{ ...stopped, canManage: false, stopped: "access" }, "A member who can manage access, create work and run agents here can press Restart beside “Analyze new incidents” in Telemetry settings."],
      [{ on: true, operator: true, canManage: false, active: false, stopped: "connection" }, "See why in Telemetry settings."],
    ]) {
      handoff = state;
      await page.reload();
      await detail.getByText(`Investigate has stopped for this project. ${says}`, { exact: true }).waitFor();
      if (state.canManage) await capture(page, `investigate-stopped-${view}`);
      assert.equal(await investigate.count(), 0, "Investigate is not offered while its hand-off waits for a person");
    }
    for (const recovers of ["signals", "cursor"]) {
      handoff = { ...stopped, canManage: true, stopped: recovers };
      await page.reload();
      await investigate.click({ trial: true });
    }
    unreadable = true;
    await page.reload();
    await investigate.click({ trial: true });
  } finally { await page.close(); }
}

// Create alert shows only on a record this member's alerts count.
async function createAlert(width, view, { scope, platform, listed = true, refused = false, shown }) {
  const span = { ...entries.traces, scope, attributes: { "http.response.status_code": "503" } };
  const page = await fixture(width, { manager: listed, spans: [span],
    list: (route, path) => body(route, { items: [path === "traces" ? span : { ...entries.errors, scope, environment: "qa" }] }) });
  await page.route("**/api/v1/alerts", route => refused ? body(route, { error: "Alerts are unavailable." }, 503) : body(route, {
    projects: listed ? [{ id: project, orgId: "org-1", name: "Studio", platform }] : [], agents: [], destinations: [], items: [],
  }));
  try {
    const signal = view === "traces" ? traceId : "error-1";
    const settings = page.waitForResponse("**/api/v1/alerts", { timeout: 2000 }).catch(() => {});
    await page.goto(`${origin}#${new URLSearchParams({ signals: "", view, signal })}`);
    await settings;
    const detail = page.locator('[data-panel-id="detail"]');
    await detail.getByText(view === "traces" ? "Span ID" : "Error code", { exact: true }).waitFor();
    const create = detail.getByRole("button", { name: "Create alert", exact: true });
    if (shown) await create.waitFor();
    else await page.waitForTimeout(200);
    await capture(page, `create-alert-${view}-${scope}-${platform ? "platform" : "ordinary"}-${listed ? "manager" : "member"}`);
    assert.equal(await create.count(), shown ? 1 : 0);
  } finally { await page.close(); }
}

async function errorMute(width, manager = true) {
  const entry = { issue_id: "db", reason: "Known issue", muted_by_name: "Viewer", muted_until: new Date(now + 7 * 24 * hour).toISOString() };
  let items = manager ? [] : [entry];
  let unavailable = false;
  let writes = 0;
  const page = await fixture(width, { manager });
  await page.route(url => url.pathname === base && url.searchParams.get("view") === "incidents", route =>
    body(route, { items: [{ ...incidents[0], scope: "product", service: "queue", kind: "service.error_log", issue_id: "db" }] }));
  await page.route(url => url.pathname === `${base}/error-mutes`, route => {
    const method = route.request().method();
    if (method !== "GET") {
      writes++;
      if (unavailable) return body(route, { error: "Signals is unavailable." }, 503);
      if (method === "POST") assert.deepEqual(route.request().postDataJSON(), { incidentId: "open", days: 7, reason: "Known issue" });
      items = method === "POST" ? [entry] : [];
    }
    return body(route, { supported: true, canManage: manager, items });
  });
  try {
    await page.goto(`${origin}#signals&view=incidents&signal=open`);
    const mute = page.getByRole("button", { name: "Mute this error", exact: true });
    const end = page.getByRole("button", { name: "Unmute", exact: true });
    if (!manager) {
      await page.getByText("Muted until", { exact: false }).waitFor();
      assert.equal(await mute.count() + await end.count(), 0);
      assert.equal(writes, 0);
      return;
    }
    await mute.click();
    await page.getByText("Failing routes can still open incidents.", { exact: true }).waitFor();
    await capture(page, "error-mute");
    assert.equal(await page.getByRole("button", { name: "7 days", exact: true }).getAttribute("aria-pressed"), "true");
    await page.getByLabel("Reason", { exact: true }).fill("Known issue");
    await page.getByRole("button", { name: "Mute", exact: true }).click();
    await end.waitFor();
    await page.getByRole("button", { name: "Close incident", exact: true }).waitFor();
    unavailable = true;
    await end.click();
    await page.getByRole("alert").filter({ hasText: "Signals is unavailable." }).waitFor();
    unavailable = false;
    await end.click();
    await mute.waitFor();
    assert.equal(writes, 3);
  } finally { await page.close(); }
}

async function longUnit(width) {
  const units = { long: "organization_member_notification_preferences", plain: "1", noted: "{request}", short: "ms" };
  const page = await fixture(width, { list: (route, path, params) => path === "metrics/series"
    ? body(route, { step_seconds: 60, attributes: [], series: [{ label: "", points: [20, 35, 28].map((value, i) => ({ timestamp: new Date(now - (30 - i) * minute).toISOString(), value })) }] })
    : body(route, { items: Object.entries(units).map(([name, unit]) => ({ name, type: "gauge", unit })) }) });
  try {
    const plot = {}, scale = {};
    for (const [name, unit] of Object.entries(units)) {
      await page.goto(`${origin}#${new URLSearchParams({ signals: "", view: "metrics", signal: JSON.stringify([name, "gauge", unit]) })}`);
      const detail = page.getByRole("region", { name: "Metric details" });
      await detail.getByRole("heading", { name, exact: true }).waitFor();
      await detail.locator(".signal-chart-plot svg").first().waitFor();
      const chart = await detail.locator(".signal-chart").boundingBox();
      plot[name] = (await detail.locator(".signal-chart-plot").boundingBox()).width / chart.width;
      scale[name] = (await detail.locator(".signal-chart-scale").innerText()).replace(/\s+/g, " ").trim();
      await capture(page, `unit-${name}`);
    }
    assert.ok(plot.long > 0.5, `A long unit leaves the chart most of its width, got ${plot.long}`);
    assert.ok(plot.short > plot.long, "A short unit takes no more room than it needs");
    assert.deepEqual([scale.plain, scale.noted, scale.short], ["35 20", "35 20", "35 ms 20 ms"], "Neither the unit 1 nor a note in braces is printed");
  } finally { await page.close(); }
}

async function errorRows(width) {
  const items = [
    { ...entries.errors, event_id: "error-1", error_code: "lock_renewal_failed", message: "" },
    { ...entries.errors, event_id: "error-2", error_code: "write_failed", message: "duplicate key value violates a unique constraint ".repeat(20) },
  ];
  const page = await fixture(width, { list: (route, path) => body(route, { items: path === "errors" ? items : [] }) });
  try {
    await page.goto(`${origin}#signals&view=errors`);
    const row = page.getByRole("button", { name: "Open lock_renewal_failed", exact: true });
    await row.waitFor();
    const long = page.getByRole("row").filter({ hasText: "duplicate key" });
    const time = long.locator("time").filter({ visible: true });
    assert.equal(await time.evaluate(element => element.getClientRects().length), 1, "Last seen stays on one line beside a long message");
    const cdp = await page.context().newCDPSession(page);
    const { nodes } = await cdp.send("Accessibility.getFullAXTree");
    const button = nodes.find(node => node.role?.value === "button" && node.name?.value.startsWith("Open duplicate key"));
    assert.equal(button.description?.value ?? "", width === 390 ? await time.innerText() : "", "A phone row's button says when, once");
    await capture(page, "error-rows");
    await row.click();
    await page.getByRole("region", { name: "Error details" }).getByRole("heading", { name: "lock_renewal_failed", exact: true }).waitFor();
  } finally { await page.close(); }
}

const failures = [];
let matched = 0;
try {
  for (const width of [1280, 390]) {
    const scenarios = [
      ...Object.keys(labels).flatMap(view => [1, 24].map(range => [`${view} ${range}h`, () => movingWindow(width, view, range)])),
      ["absolute metric evidence", () => metricEvidence(width)],
      ...Object.keys(labels).flatMap(view => [
        [`empty page ${view}: exhaustion`, () => emptyPage(width, view, 2)],
        [`empty page ${view}: cap`, () => emptyPage(width, view, 5)],
      ]),
      ["empty page errors: links", () => emptyErrorsLinks(width)],
      ["empty words", () => emptyWords(width)],
      ["long, plain and short units", () => longUnit(width)],
      ["error rows", () => errorRows(width)],
      ["empty page: stops on a match", () => emptyPage(width, "traces", 3, "match")],
      ["empty page: retries a failed page", () => emptyPage(width, "traces", 2, "failure")],
      ["error detail retry", () => errorRetry(width)],
      ...["match", "retry", "cap"].map(outcome =>
        [`error continuation ${outcome}`, () => errorContinuation(width, outcome)]),
      ["keep paged error open", () => keepPagedErrorOpen(width)],
      ...(width === 1280 ? [["search with error open", () => searchWithErrorOpen(width)]] : []),
      ["trace errors", () => traceErrors(width)],
      ...["traces", "metrics"].map(view => [`investigate off ${view}`, () => investigateOff(width, view)]),
      ...["traces", "errors"].flatMap(view => [
        { scope: "product", platform: false, shown: true },
        { scope: "system", platform: false, shown: false },
        { scope: "system", platform: true, shown: true },
        { scope: "product", platform: true, shown: false },
        { scope: "product", platform: false, listed: false, shown: false },
        { scope: "product", platform: false, refused: true, shown: false },
      ].map(options => [`create alert ${view} ${options.scope} ${options.platform ? "platform" : "ordinary"} ${options.listed ?? true}${options.refused ? " refused" : ""}`, () => createAlert(width, view, options)])),
      ["member open incident", () => incidentClose(width, false, "open")],
      ["manager open incident", () => incidentClose(width, true, "open")],
      ["manager recovered incident", () => incidentClose(width, true, "recovered")],
      ["error mute admin", () => errorMute(width)],
      ["error mute member", () => errorMute(width, false)],
    ];
    for (const [name, run] of scenarios) {
      if (process.env.SIGNALS_CASE && !name.includes(process.env.SIGNALS_CASE)) continue;
      matched++;
      try { await run(); }
      catch (error) {
        const failure = new Error(`${width}px ${name}: ${error.message}`);
        console.error(failure.message);
        failures.push(failure);
      }
    }
  }
  assert.ok(matched, `No Signals state scenario matched ${process.env.SIGNALS_CASE}`);
  if (pageErrors.length || failures.length) throw new AggregateError([...failures, ...pageErrors], "Signals state regressions");
} finally {
  await browser.close();
  await server.close();
}
