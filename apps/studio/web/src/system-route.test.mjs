import test from "node:test";
import assert from "node:assert/strict";
import { isSystemHash, systemHash, systemRoute } from "./system-route.mjs";

const convUuid = "c01a11b5-c713-49f0-ba59-671783682db9";
const projectUuid = "6347876f-a50f-4660-8610-786d3694b582";

test("isSystemHash matches bare #system and #system&... without matching Knowledge system=true", () => {
  assert.equal(isSystemHash("#system"), true);
  assert.equal(isSystemHash("system"), true);
  assert.equal(isSystemHash(`#system&conversation=${convUuid}`), true);
  assert.equal(isSystemHash(`#system&project=${projectUuid}&conversation=${convUuid}`), true);
  assert.equal(isSystemHash(`#knowledge&project=${projectUuid}&system=true`), false);
  assert.equal(isSystemHash("#system=true"), false);
  assert.equal(isSystemHash("#system-other"), false);
  assert.equal(isSystemHash("#thread=123"), false);
  assert.equal(isSystemHash(""), false);
  assert.equal(isSystemHash(null), false);
});

test("systemRoute and systemHash round-trip bare #system and #system&conversation=<id>", () => {
  assert.equal(systemHash(), "system");
  assert.equal(systemHash({ conversation: null }), "system");
  assert.deepEqual(systemRoute("#system"), { conversation: null, project: null });

  const withUuid = systemHash({ conversation: convUuid });
  assert.equal(withUuid, `system&conversation=${convUuid}`);
  assert.deepEqual(systemRoute(`#${withUuid}`), { conversation: convUuid, project: null });

  const withFixtureId = systemHash({ conversation: "conv-1" });
  assert.equal(withFixtureId, "system&conversation=conv-1");
  assert.deepEqual(systemRoute(`#${withFixtureId}`), { conversation: "conv-1", project: null });

  const withProject = systemHash({ project: projectUuid, conversation: convUuid });
  assert.equal(withProject, `system&project=${projectUuid}&conversation=${convUuid}`);
  assert.deepEqual(systemRoute(`#${withProject}`), { conversation: convUuid, project: projectUuid });
});

test("systemRoute and systemHash reject invalid conversation and project identifiers", () => {
  assert.deepEqual(systemRoute("#system&conversation=../threads"), { conversation: null, project: null });
  assert.deepEqual(systemRoute("#system&conversation=foo/bar"), { conversation: null, project: null });
  assert.deepEqual(systemRoute("#system&conversation="), { conversation: null, project: null });
  assert.deepEqual(systemRoute("#system&project=not-a-uuid&conversation=conv_2"), { conversation: "conv_2", project: null });
  assert.deepEqual(systemRoute(`#knowledge&conversation=${convUuid}&system=true`), { conversation: null, project: null });

  assert.equal(systemHash({ conversation: "../threads" }), "system");
  assert.equal(systemHash({ project: "not-a-uuid", conversation: "conv_2" }), "system&conversation=conv_2");
});
