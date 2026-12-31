import test from "node:test";
import assert from "node:assert/strict";
import { answerIncident, feedbackAbout, signalsRoute, signalsHash, isSignalsHash, signalKey, inferenceReference, signalDuration, signalLabel, metricSegments, timestampNanos, traceErrorNote, traceRows, traceSpanKey, thresholdComparison, productFailure, evidenceTitle, errorRowKey, sourceChoices, unitLabel } from "./signals.mjs";

test("Signals detail routes preserve the selected view and trace across navigation", () => {
  const key = "abc123:def456";
  const hash = `#${signalsHash("inference", key)}`;
  assert.equal(isSignalsHash(hash), true);
  assert.deepEqual(signalsRoute(hash), { view: "inference", signal: key });
  assert.deepEqual(signalsRoute(`#${signalsHash("inference")}`), { view: "inference", signal: "" });
  assert.equal(isSignalsHash("#thread=signals"), false);
  assert.equal(signalsRoute("#signals&view=unknown").view, "traces");
});

test("Trace history targets one span without confusing calls sharing a trace", () => {
  const key = inferenceReference("clickstack:source:trace:abc123:span:def456");
  assert.equal(key, signalKey({ trace_id: "abc123", span_id: "def456" }));
  assert.notEqual(key, signalKey({ trace_id: "abc123", span_id: "def457" }));
  assert.equal(inferenceReference("unrecognized reference"), "");
});

test("Absent timing is distinct from a measured zero", () => {
  assert.equal(signalDuration(null), "—");
  assert.equal(signalDuration(undefined), "—");
  assert.equal(signalDuration(0), "0 ms");
  assert.equal(signalDuration(75.9), "76 ms");
  assert.equal(signalDuration(1547), "1.55 s");
  assert.equal(signalLabel("openrouter.chat"), "OpenRouter");
  assert.equal(signalLabel("inference.failed"), "Inference failed");
});


test("Error text that was cut never looks like an error without text", () => {
  const note = (message, stacktrace, cut) => traceErrorNote({ message, stacktrace, cut });
  assert.equal(note("Failed", "", false), "");
  assert.equal(note("", "", false), "The app sent no message or stack for this error.");
  assert.equal(note("", "", true), "The error text was too long to show.");
  for (const [message, stack] of [["Failed", "at a"], ["", "at a"], ["Failed", ""]]) {
    assert.equal(note(message, stack, true), "The error text was too long. Only part of it is shown.");
  }
});

test("A trace link pins its project, time window, and selected scoped span", () => {
  const span = traceSpanKey({ scope: "product", environment: "qa", span_id: "span" });
  const context = { project: "project", start: "2026-11-07T10:00:00Z", end: "2026-11-07T11:00:00Z", scope: "product", environment: "qa", span };
  assert.deepEqual(signalsRoute(signalsHash("traces", "trace", context)), { view: "traces", signal: "trace", ...context });
});

test("Waterfall positions spans at their nanosecond timestamps without mixing parents across environments", () => {
  const root = { scope: "product", environment: "qa", span_id: "root" };
  const child = { ...root, span_id: "child", parent_span_id: "root" };
  const other = { ...child, environment: "production" };
  assert.deepEqual(traceRows([root, child, other]).map(({ span, depth }) => [span.environment, span.span_id, depth]),
    [["qa", "root", 0], ["qa", "child", 1], ["production", "child", 0]]);
  const start = timestampNanos("2026-11-07T10:00:00.000000001Z");
  const end = timestampNanos("2026-11-07T10:00:00.000000051Z");
  assert.equal(end - start, 50n);
});

test("A chart preserves measured zero and splits at explicit and implicit gaps", () => {
  const points = [0, 1, null, 4, 5, undefined, 0].flatMap((value, second) => value === undefined ? [] :
    [{ timestamp: new Date(second * 1000).toISOString(), value }]);
  assert.deepEqual(metricSegments(points, 1).map(segment => segment.map(point => point.value)), [[0, 1], [4, 5], [0]]);
});


test("Alerts remain in their selected Signals project", () => {
  assert.deepEqual(signalsRoute(`#${signalsHash("alerts", "", { project: "project-one" })}`),
    { view: "alerts", signal: "", project: "project-one" });
  assert.deepEqual(signalsRoute(`#${signalsHash("errors", "error-one", { project: "project-one" })}`),
    { view: "errors", signal: "error-one", project: "project-one" });
});

test("a feedback row says whether a report is about a tool or the product", () => {
  assert.equal(feedbackAbout("product"), "Product");
  assert.equal(feedbackAbout("tool"), "Tool");
  assert.equal(feedbackAbout(undefined), "Tool");
});

test("A product incident reads as its failed share or error-log count and is named by its route", () => {
  assert.deepEqual(["gt", "gte", "lt", "lte", "eq"].map(thresholdComparison), ["Above", "At or above", "Below", "At or below", ""]);
  assert.equal(productFailure({ value: 0.1, threshold: 0.05, operator: "gte", product: { requests: 40 } }), "4 of 40 requests failed (10%), at or above 5%");
  assert.equal(productFailure({ value: 1, threshold: 0.05, operator: "gte", product: { requests: 1 } }), "1 of 1 request failed (100%), at or above 5%");
  assert.equal(productFailure({ value: 3, threshold: 1, operator: "gte", product: {} }), "3 error logs, at or above 1");
  assert.equal(productFailure({ value: 1, threshold: 1, operator: "gte", product: {} }), "1 error log, at or above 1");
  const errors = [{ error_type: "" }, { error_type: "PaymentDeclined" }];
  assert.equal(evidenceTitle({ service: "checkout", evidence: { product: { route: "POST /orders/{id}", errors } } }), "checkout: POST /orders/{id}");
  assert.equal(evidenceTitle({ service: "worker", evidence: { product: { route: "", errors } } }), "worker: PaymentDeclined");
  assert.equal(evidenceTitle({ service: "mailer", evidence: { product: { route: "" } } }), "mailer");
  assert.equal(evidenceTitle({ evidence: { name: "http.duration" } }), "http.duration");
  assert.notEqual(errorRowKey({ group_id: "g", release: "2.4.1" }), errorRowKey({ group_id: "g", release: "2.4.0" }));
});

test("the unit 1 reads as no unit", () => {
  assert.deepEqual(["1", "", "ms", "10"].map(unit => unitLabel(unit)), ["", "", "ms", "10"]);
  assert.deepEqual(["1", "", "ms"].map(unit => unitLabel(unit, true)), ["per second", "per second", "ms/s"]);
});

test("a unit that is only a note in braces reads as no unit", () => {
  assert.equal(unitLabel("{request}"), "");
  assert.equal(unitLabel("{request}", true), "per second");
  assert.deepEqual(["{request}/s", "By/{packet}", "{a}/{b}"].map(unit => unitLabel(unit)), ["{request}/s", "By/{packet}", "{a}/{b}"], "part of a longer unit stays");
});

test("source choices offer only the sources the project can read", () => {
  assert.deepEqual(sourceChoices(undefined), []);
  assert.deepEqual(sourceChoices({ items: [{ scope: "product", environment: "prod" }], scopes: ["product"] }), ["product"]);
  assert.deepEqual(sourceChoices({ items: [{ scope: "system", environment: "prod" }], scopes: ["system", "inference", "delivery", "product"] }),
    ["system", "inference", "delivery", "product"]);
});

test("An answer links only the incident of its own project that Studio's last line names", () => {
  const [project, incident] = ["11111111-1111-4111-8111-111111111111", "7d1f6a0c-3b52-4c0e-9a51-2f7c8e4b1d90"];
  const answer = (text, owner = project) => `${text}\n\nIncident: https://hamster.example/projects/${owner}/incidents/${incident}`;
  assert.deepEqual(answerIncident(answer("Claims fail."), project), { text: "Claims fail.", incident });
  for (const text of ["Claims fail.", answer("Theirs", incident), `${answer("Quoted")} says the log`, "Claims fail.\n\nIncident: https://evil.example/"]) {
    assert.deepEqual(answerIncident(text, project), { text, incident: "" });
  }
});
