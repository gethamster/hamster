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
  knowledgeSearchKey,
  intelligencePresentationKey,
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
    (o, p, u) => settingsQueryKey(o, p, u, "source"),
    (o, p, u) => settingsQueryKey(o, p, u, "source-github"),
    (o, p, u) => settingsQueryKey(o, p, u, "source-our-git-available"),
    (o, p, u) => settingsQueryKey(o, p, u, "resource-access"),
    (o, p, u) => threadDetailKey(o, p, u, "thread-1"),
    (o, p, u) => chiefConversationsKey(o, p, u),
    (o, p, u) => chiefConversationSnapshotKey(o, p, u, "conv-1"),
    (o, p, u) => chiefEndedQuestionsKey(o, p, u, "conv-1"),
    (o, p, u) => knowledgeSearchKey(o, p, u, "deploy"),
    (o, p, u) => intelligencePresentationKey(o, p, u, "conv-1"),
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

test("settingsQueryKey for models isolates by userId and connectionId and shares a user-scoped prefix", () => {
  const prefixA = settingsQueryKey("", "", "user-1", "models");
  const settingsA = settingsQueryKey("", "", "user-1", "models", "settings");
  const settingsB = settingsQueryKey("", "", "user-2", "models", "settings");
  const agentsA = settingsQueryKey("", "", "user-1", "models", "coding-agents");
  const agentsB = settingsQueryKey("", "", "user-2", "models", "coding-agents");
  const catalogConn1 = settingsQueryKey("", "", "user-1", "models", "catalog", "conn-1");
  const catalogConn2 = settingsQueryKey("", "", "user-1", "models", "catalog", "conn-2");
  const catalogOtherUser = settingsQueryKey("", "", "user-2", "models", "catalog", "conn-1");

  assert.notDeepEqual(settingsA, settingsB);
  assert.notDeepEqual(agentsA, agentsB);
  assert.notDeepEqual(catalogConn1, catalogConn2);
  assert.notDeepEqual(catalogConn1, catalogOtherUser);
  assert.notDeepEqual(settingsA, agentsA);
  assert.notDeepEqual(settingsA, catalogConn1);

  for (const key of [settingsA, agentsA, catalogConn1]) {
    assert.deepEqual(key.slice(0, prefixA.length), prefixA, "all models keys must share the user-scoped models prefix");
  }
});

test("knowledgeSearchKey and intelligencePresentationKey isolate by query and conversationId", () => {
  assert.deepEqual(
    knowledgeSearchKey("org-1", "proj-1", "user-1", ""),
    ["knowledge", "search", "org-1", "proj-1", "user-1", ""],
  );
  assert.notDeepEqual(
    knowledgeSearchKey("org-1", "proj-1", "user-1", "alpha"),
    knowledgeSearchKey("org-1", "proj-1", "user-1", "beta"),
  );
  assert.deepEqual(
    intelligencePresentationKey("org-1", "proj-1", "user-1", "conv-1"),
    ["intelligence", "presentation", "org-1", "proj-1", "user-1", "conv-1"],
  );
  assert.notDeepEqual(
    intelligencePresentationKey("org-1", "proj-1", "user-1", "conv-1"),
    intelligencePresentationKey("org-1", "proj-1", "user-1", "conv-2"),
  );
});

test("settingsQueryKey for Wave 3B settings tabs isolates by orgId, userId, and month", () => {
  // User-scoped tabs: providers, agent-connections, alerts
  for (const section of ["providers", "agent-connections", "alerts"]) {
    const user1 = settingsQueryKey("", "", "user-1", section);
    const user2 = settingsQueryKey("", "", "user-2", section);
    assert.notDeepEqual(user1, user2, `${section} must isolate by userId`);
    assert.equal(user1[3], "user-1");
    assert.equal(user1[4], section);
  }

  // Org + user-scoped tabs: slack-dm, identity
  for (const section of ["slack-dm", "identity"]) {
    const base = settingsQueryKey("org-a", "", "user-1", section);
    const otherOrg = settingsQueryKey("org-b", "", "user-1", section);
    const otherUser = settingsQueryKey("org-a", "", "user-2", section);
    assert.notDeepEqual(base, otherOrg, `${section} must isolate by orgId`);
    assert.notDeepEqual(base, otherUser, `${section} must isolate by userId`);
    assert.equal(base[1], "org-a");
    assert.equal(base[3], "user-1");
    assert.equal(base[4], section);
  }

  // Org + user + month-scoped tab: usage
  const nov = settingsQueryKey("org-a", "", "user-1", "usage", "2026-11");
  const dec = settingsQueryKey("org-a", "", "user-1", "usage", "2026-12");
  const otherOrg = settingsQueryKey("org-b", "", "user-1", "usage", "2026-11");
  const otherUser = settingsQueryKey("org-a", "", "user-2", "usage", "2026-11");
  assert.notDeepEqual(nov, dec, "usage must isolate by month");
  assert.notDeepEqual(nov, otherOrg, "usage must isolate by orgId");
  assert.notDeepEqual(nov, otherUser, "usage must isolate by userId");
  assert.equal(nov[1], "org-a");
  assert.equal(nov[3], "user-1");
  assert.equal(nov[4], "usage");
  assert.equal(nov[5], "2026-11");
});
