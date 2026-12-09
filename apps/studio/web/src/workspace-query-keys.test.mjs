import assert from "node:assert/strict";
import test from "node:test";
import {
  queryScope,
  releasesChangesKey,
  releasesChangeDetailKey,
  releasesSourceProviderKey,
  releasesBuildsKey,
  releasesBuildDetailKey,
  systemReleasesKey,
  signalsQueryKey,
  settingsQueryKey,
  threadDetailKey,
  chiefConversationsKey,
  chiefConversationSnapshotKey,
  chiefEndedQuestionsKey,
} from "./workspace-query-keys.mjs";

test("queryScope always encodes [orgId, projectId, userId] in order", () => {
  assert.deepEqual(queryScope("org-1", "proj-1", "user-1"), ["org-1", "proj-1", "user-1"]);
  assert.deepEqual(queryScope(null, undefined, ""), ["", "", ""]);
});

test("all query keys strictly isolate by orgId, projectId, and userId", () => {
  const factories = [
    (o, p, u) => releasesChangesKey(o, p, u),
    (o, p, u) => releasesChangeDetailKey(o, p, u, "change-1"),
    (o, p, u) => releasesSourceProviderKey(o, p, u),
    (o, p, u) => releasesBuildsKey(o, p, u, "repo-1"),
    (o, p, u) => releasesBuildDetailKey(o, p, u, "repo-1", "build-1"),
    (o, p, u) => signalsQueryKey(o, p, u, "/api/v1/telemetry/traces"),
    (o, p, u) => settingsQueryKey(o, p, u, "organization"),
    (o, p, u) => threadDetailKey(o, p, u, "thread-1"),
    (o, p, u) => chiefConversationsKey(o, p, u),
    (o, p, u) => chiefConversationSnapshotKey(o, p, u, "conv-1"),
    (o, p, u) => chiefEndedQuestionsKey(o, p, u, "conv-1"),
  ];

  for (const makeKey of factories) {
    const base = makeKey("org-a", "proj-1", "user-1");
    const otherOrg = makeKey("org-b", "proj-1", "user-1");
    const otherProject = makeKey("org-a", "proj-2", "user-1");
    const otherUser = makeKey("org-a", "proj-1", "user-2");

    assert.notDeepEqual(base, otherOrg, "org switch must produce a distinct query key");
    assert.notDeepEqual(base, otherProject, "project switch must produce a distinct query key");
    assert.notDeepEqual(base, otherUser, "account/user switch must produce a distinct query key");
  }
});

test("releasesBuildsKey and releasesBuildDetailKey isolate by repositoryId and buildId, and systemReleasesKey isolates by userId", () => {
  assert.notDeepEqual(
    releasesBuildsKey("org-a", "proj-1", "user-1", "repo-1"),
    releasesBuildsKey("org-a", "proj-1", "user-1", "repo-2"),
  );
  assert.notDeepEqual(
    releasesBuildDetailKey("org-a", "proj-1", "user-1", "repo-1", "build-1"),
    releasesBuildDetailKey("org-a", "proj-1", "user-1", "repo-2", "build-1"),
  );
  assert.notDeepEqual(
    releasesBuildDetailKey("org-a", "proj-1", "user-1", "repo-1", "build-1"),
    releasesBuildDetailKey("org-a", "proj-1", "user-1", "repo-1", "build-2"),
  );
  assert.notDeepEqual(systemReleasesKey("user-1"), systemReleasesKey("user-2"));
});
