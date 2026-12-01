import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { buildToolIndex, toolLabel } from "./mcp-surface-index.mjs";

const atlas = JSON.parse(readFileSync(new URL("./flows/mcp-surface.json", import.meta.url), "utf8"));
const loadFlow = file => JSON.parse(readFileSync(new URL(`./flows/${file}`, import.meta.url), "utf8"));
const chat = (...mcp) => ({ chat: [{ from: "bot", text: "Example", mcp }] });

test("authored nested calls override inventory, preserve gaps, and aggregate effective first use", () => {
  const first = { server: "instance", name: "first", journeySteps: [{ flow: "sample", step: "later" }] };
  const second = { server: "account", name: "second", journeySteps: [{ flow: "sample", step: "early" }] };
  const fallback = { server: "account", name: "fallback", journeySteps: [{ flow: "sample", step: "plain" }] };
  const gap = { name: "A real missing operation", group: "sample" };
  const index = buildToolIndex({
    operations: [second, first, fallback],
    stepCoverage: { "1-sample.json#early": { missing: [gap] } },
  }, { "1-sample.json": {
    id: "sample",
    steps: [
      { id: "early", screens: [chat("first"), { conversation: { screens: [chat("second", "first", "unknown?keep=raw")] } }] },
      { id: "later", screens: [chat("second", "unknown?keep=raw", "another unknown")] },
      { id: "plain", screens: [chat()] },
    ],
    observed: { browser: [{ screens: [chat("not authored")] }] },
  } });
  assert.deepEqual(index.byStep["sample#early"], { tools: [first, second], missing: [gap], unresolved: ["unknown?keep=raw"] });
  assert.deepEqual(index.byStep["sample#later"], { tools: [second], missing: [], unresolved: ["unknown?keep=raw", "another unknown"] });
  assert.deepEqual(index.byStep["sample#plain"], { tools: [fallback], missing: [] });
  assert.deepEqual(index.byFlow.sample, { tools: [first, second, fallback], missing: [gap], unresolved: ["unknown?keep=raw", "another unknown"] });
});

test("known authored paths resolve families without changing raw source or guessing ambiguous calls", () => {
  const path = (verb, value) => ({ server: "instance", name: `${verb} ${value}`, verb, path: value, surface: "path", journeySteps: [] });
  const create = path("create", "memory?key=<key>");
  const document = path("read", "knowledge/<documentId>[?revision=<revision>]");
  const file = path("read", "knowledge/<document path>[?revision=<revision>]");
  const decision = path("update", "knowledge/<documentId>/decision?key=<key>&revision=<revision>");
  const raw = ["create memory?key=<remember-key>", "read knowledge/<lessonId>", "read knowledge/notes/export.md?revision=<reviewed>", "update knowledge/<replacementId>/decision?revision=<reviewed>&key=<accept>", "read knowledge/ambiguous", "create unknown?key=<raw>"];
  const screens = [chat(...raw)];
  const index = buildToolIndex({ operations: [create, document, file, decision] }, {
    "1-example.json": { id: "example", steps: [{ id: "step", screens }] },
  });
  assert.deepEqual(index.byStep["example#step"], {
    tools: [create, document, file, decision], missing: [], unresolved: raw.slice(4),
  });
  assert.deepEqual(screens[0].chat[0].mcp, raw, "indexing leaves authored call strings untouched");
});

test("unknown-only authored calls do not fall back to inventoried tools or become Not built", () => {
  const operation = { server: "account", name: "status", journeySteps: [{ flow: "example", step: "step" }] };
  const index = buildToolIndex({ operations: [operation] }, {
    "1-example.json": { id: "example", steps: [{ id: "step", screens: [chat("not_a_tool")] }] },
  });
  assert.deepEqual(index.byStep["example#step"], { tools: [], missing: [], unresolved: ["not_a_tool"] });
});

test("private memory authored first step excludes the inventory-only search", () => {
  const flow = loadFlow("14-private-memory.json");
  const index = buildToolIndex({ ...atlas, operations: atlas.operations.map(operation => ({
    ...operation, journeySteps: operation.journeySteps.filter(reference => reference.flow === flow.id),
  })), stepCoverage: {} }, { "14-private-memory.json": flow });
  assert.deepEqual(index.byStep["private-memory#remember-summary-preference"].tools.map(toolLabel), ["create memory"]);
});

test("Knowledge illustrations use exact authored operation families rather than broader inventory associations", () => {
  const flow = loadFlow("17-knowledge-lessons.json");
  const index = buildToolIndex({ operations: atlas.operations.map(operation => ({
    ...operation, journeySteps: operation.journeySteps.filter(reference => reference.flow === flow.id),
  })) }, { "17-knowledge-lessons.json": flow });
  const expected = {
    "inspect-imported-note": ["read knowledge/<document path>"],
    "find-current-reference": ["search knowledge", "read knowledge/<document path>"],
    "open-historical-reference": ["read knowledge/<document path>"],
    "capture-correction": ["create discovery", "read knowledge/<documentId>"],
    "review-proposed-lesson": ["search knowledge", "read knowledge/<documentId>"],
    "accept-reviewed-lesson": ["update knowledge/<documentId>/decision"],
    "reuse-the-accepted-lesson": ["create discovery", "read threads/<threadId>"],
    "propose-replacement": ["create discovery", "read knowledge/<documentId>"],
    "review-lesson-replacement": ["read knowledge/<documentId>", "update knowledge/<documentId>/decision"],
    "read-effective-guidance": ["search knowledge/context", "read knowledge/<documentId>"],
    "read-retired-lesson": ["update knowledge/<documentId>/decision", "read knowledge/<documentId>"],
    "see-how-a-lesson-is-used": ["read knowledge/<documentId>"],
  };
  for (const step of flow.steps) {
    const calls = index.byStep[`${flow.id}#${step.id}`];
    assert.deepEqual(calls.tools.map(toolLabel), expected[step.id], step.id);
    assert.equal(calls.unresolved, undefined, step.id);
  }
});

test("authored calls precede mapped steps, which replace inventory including intentional empty call sets", () => {
  const broad = {
    server: "instance", name: "broad",
    journeySteps: ["authored", "mapped", "person", "plain"].map(step => ({ flow: "sample", step })),
  };
  const first = { server: "instance", name: "first", journeySteps: [] };
  const second = { server: "instance", name: "second", journeySteps: [] };
  const gap = { name: "Report a deployment" };
  const mapped = {
    "sample#authored": { tools: [second], missing: [] },
    "sample#mapped": { tools: [second, first], missing: [gap] },
    "sample#person": { tools: [], missing: [] },
  };
  const files = { "1-sample.json": { id: "sample", steps: [
    { id: "authored", screens: [chat("first")] },
    { id: "mapped", screens: [] },
    { id: "person", screens: [chat()] },
    { id: "plain", screens: [] },
  ] } };
  const index = buildToolIndex({ operations: [broad, first, second] }, files, mapped);
  assert.deepEqual(index.byStep["sample#authored"], { tools: [first], missing: [] });
  assert.deepEqual(index.byStep["sample#mapped"], { tools: [second, first], missing: [gap] });
  assert.deepEqual(index.byStep["sample#person"], { tools: [], missing: [] }, "a mapped person step never regains broad calls");
  assert.deepEqual(index.byStep["sample#plain"], { tools: [broad], missing: [] }, "uncharted inventory remains");
  assert.deepEqual(index.byFlow.sample, { tools: [first, second, broad], missing: [gap] });
  assert.deepEqual(mapped["sample#authored"], { tools: [second], missing: [] }, "authored precedence does not mutate the map");
});

test("unknown-only authored calls still suppress mapped and inventory calls", () => {
  const operation = { server: "account", name: "status", journeySteps: [{ flow: "sample", step: "step" }] };
  const mapped = { "sample#step": { tools: [operation], missing: [] } };
  const index = buildToolIndex({ operations: [operation] }, {
    "1-sample.json": { id: "sample", steps: [{ id: "step", screens: [chat("unknown")] }] },
  }, mapped);
  assert.deepEqual(index.byStep["sample#step"], { tools: [], missing: [], unresolved: ["unknown"] });
});
