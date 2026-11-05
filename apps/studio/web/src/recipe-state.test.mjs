import test from "node:test";
import assert from "node:assert/strict";
import {
  MAX_RECIPE_BYTES, decodeUpload, defaultRepository, findingsOf, fixAdvice, recipeThreadMessage, repositoryRecipes, threadLabel, trialMessage, trialPending, uploadProblem,
} from "./recipe-state.mjs";

const repositories = [
  { provider: "github", repositoryId: "1", fullName: "acme/web" },
  { provider: "github", repositoryId: "2", fullName: "acme/api" },
];

test("marks which repositories have a recipe and what they contributed", () => {
  const records = [{ runtime: "standard", current: { sources: [{ repositoryId: "1", recipe: true, commit: "a".repeat(40) }] }, build: { sources: [{ repositoryId: 2, recipe: false }] } }];
  const shown = repositoryRecipes(repositories, records);
  assert.deepEqual(shown.map(r => [r.fullName, r.recipe, r.commit]), [["acme/web", true, "a".repeat(40)], ["acme/api", false, null]]);
  assert.equal(defaultRepository(shown), "2");
  assert.equal(defaultRepository(repositoryRecipes(repositories, [])), "1");
  assert.equal(defaultRepository([]), "");
  // Studio's listing answers from the records' sources and wins over the page's copy.
  const listed = repositoryRecipes([{ ...repositories[0], recipe: false, commit: "b".repeat(40) }, { ...repositories[1], recipe: null, commit: null }], records);
  assert.deepEqual(listed.map(r => [r.recipe, r.commit]), [[false, "b".repeat(40)], [false, null]]);
});

test("accepts UTF-8 text uploads within 10 KiB", () => {
  assert.deepEqual(decodeUpload(new TextEncoder().encode("ARG BASE\n")), { text: "ARG BASE\n" });
  assert.match(decodeUpload(new Uint8Array([0xff, 0xfe, 0x41])).error, /UTF-8/);
  assert.match(decodeUpload(new Uint8Array([0x41, 0])).error, /text/);
  assert.match(decodeUpload(new Uint8Array(MAX_RECIPE_BYTES + 1)).error, /10 KiB/);
  assert.equal(decodeUpload(new Uint8Array(MAX_RECIPE_BYTES).fill(0x23)).text.length, MAX_RECIPE_BYTES);
  assert.equal(uploadProblem("FROM x"), "");
  assert.match(uploadProblem("  "), /Paste/);
  assert.match(uploadProblem("é".repeat(MAX_RECIPE_BYTES / 2 + 1)), /10 KiB/);
});

test("explains a refused production Dockerfile in plain words", () => {
  const report = { ok: false, productionLike: true, findings: [
    { severity: "error", code: "not-from-base", message: "x" },
    { severity: "error", code: "copies-whole-tree", message: "y" },
    { severity: "warning", code: "no-verify", message: "z" },
  ] };
  const { errors, warnings } = findingsOf(report);
  assert.equal(errors.length, 2);
  assert.equal(warnings.length, 1);
  const advice = fixAdvice(report);
  assert.match(advice[0], /runs your application/);
  assert.ok(advice.some(line => line.includes("FROM ${BASE}")));
  assert.ok(advice.some(line => line.includes("never the whole repository")));
  assert.deepEqual(fixAdvice({ ok: true, findings: [] }), []);
});

test("trial states and refusals", () => {
  assert.equal(trialPending({ status: "building" }), true);
  assert.equal(trialPending({ status: "passed" }), false);
  assert.match(trialMessage({ status: 409 }), /already running/);
  assert.match(trialMessage({ status: 429 }), /too many/);
  assert.match(trialMessage({ status: 404 }), /not available/);
});

test("names who started a repository's recipe thread, for everyone in the project", () => {
  const now = Date.parse("2026-11-05T12:00:00Z");
  const thread = { id: "t-1", startedBy: { id: "u-1", name: "Ada" }, startedAt: "2026-11-05T09:00:00Z", state: "running" };
  assert.equal(threadLabel(thread, now), "Recipe thread started by Ada 3 hours ago");
  assert.equal(threadLabel({ id: "t-2" }, now), "Recipe thread started by a project member");
  assert.equal(threadLabel(null, now), "");
  const shown = repositoryRecipes([{ repositoryId: "1", fullName: "acme/web", thread }], []);
  assert.equal(shown[0].thread, thread);
  assert.match(recipeThreadMessage({ status: 403 }), /permission/);
  assert.match(recipeThreadMessage({ status: 409, message: "Delegated work runs under your connected agent." }), /connected agent/);
});

test("a repository no build has read yet has an unknown recipe, not none", () => {
  assert.equal(repositoryRecipes([{ ...repositories[0], recipe: null }], [])[0].recipe, null);
});
