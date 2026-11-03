import test from "node:test";
import assert from "node:assert/strict";
import { signalsRoute, signalsHash, isSignalsHash, signalKey, inferenceReference, signalDuration, signalLabel } from "./signals.mjs";

test("Signals detail routes preserve the selected view and trace across navigation", () => {
  const key = "abc123:def456";
  const hash = `#${signalsHash("inference", key)}`;
  assert.equal(isSignalsHash(hash), true);
  assert.deepEqual(signalsRoute(hash), { view: "inference", signal: key });
  assert.deepEqual(signalsRoute(`#${signalsHash("inference")}`), { view: "inference", signal: "" });
  assert.equal(isSignalsHash("#thread=signals"), false);
  assert.equal(signalsRoute("#signals&view=unknown").view, "issues");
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
