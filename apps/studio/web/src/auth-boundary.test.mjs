import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import {
  consumeSessionBootstrap,
  reconcileSession,
  resetSessionBootstrap,
  sessionsEqual,
  startSessionBootstrap,
  usesWorkspaceLoadingShell,
} from "./auth/session-bootstrap.mjs";

const sampleSession = () => ({
  csrfToken: "csrf-123",
  user: { id: "u-1", name: "Ada", email: "ada@example.com" },
  organizations: [{ id: "org-1", name: "Acme", canManageOrganization: true }],
  projects: [{ id: "proj-1", orgId: "org-1", name: "Web", archived: false, canReadGit: true }],
  canManageInstance: false,
});

test("startSessionBootstrap fires GET /auth/session eagerly once and skips consent/device routes", async () => {
  resetSessionBootstrap();
  const calls = [];
  const fakeFetch = (url, init) => {
    calls.push({ url, init });
    return Promise.resolve({ ok: true, status: 200 });
  };

  assert.equal(startSessionBootstrap(fakeFetch, "/agent-consent"), null);
  assert.equal(startSessionBootstrap(fakeFetch, "/git-device"), null);
  assert.equal(calls.length, 0);

  const first = startSessionBootstrap(fakeFetch, "/");
  const second = startSessionBootstrap(fakeFetch, "/");
  assert.equal(first, second, "idempotent while bootstrap is in flight");
  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, "/auth/session");
  assert.deepEqual(calls[0].init, { credentials: "same-origin", cache: "no-store" });

  const consumed = consumeSessionBootstrap();
  assert.equal(consumed, first);
  assert.equal(consumeSessionBootstrap(), null, "bootstrap is consumed only once");
  await consumed;
  resetSessionBootstrap();
});

test("reconcileSession preserves session reference on unchanged refresh and updates when fields change", () => {
  const initial = sampleSession();
  const identicalCopy = sampleSession();
  assert.notEqual(initial, identicalCopy);
  assert.equal(sessionsEqual(initial, identicalCopy), true);
  assert.equal(reconcileSession(initial, identicalCopy), initial, "unchanged refresh keeps exact reference");

  const rotatedCsrf = { ...sampleSession(), csrfToken: "csrf-456" };
  assert.equal(reconcileSession(initial, rotatedCsrf), rotatedCsrf, "changed csrfToken yields new session");

  const changedProject = sampleSession();
  changedProject.projects[0].archived = true;
  assert.equal(reconcileSession(initial, changedProject), changedProject, "changed nested project yields new session");

  assert.equal(reconcileSession(null, initial), initial);
  assert.equal(reconcileSession(initial, null), null);
});

test("unchanged session refresh preserves memoized AuthContext value identity", () => {
  const refresh = async () => {};
  const logout = async () => {};
  let memoDeps = null;
  let memoValue = null;
  const useMemoLike = (factory, deps) => {
    if (memoDeps && deps.every((dep, idx) => Object.is(dep, memoDeps[idx]))) return memoValue;
    memoDeps = deps;
    memoValue = factory();
    return memoValue;
  };

  const session1 = sampleSession();
  const ctx1 = useMemoLike(() => ({ session: session1, refresh, logout }), [session1, refresh, logout]);

  // Simulate focus / 5m refresh returning a fresh JSON object with identical data.
  const session2 = reconcileSession(session1, sampleSession());
  const ctx2 = useMemoLike(() => ({ session: session2, refresh, logout }), [session2, refresh, logout]);
  assert.equal(ctx2, ctx1, "unchanged session refresh preserves context object identity");

  // Simulate a real session change (new project added).
  const updatedPayload = sampleSession();
  updatedPayload.projects.push({ id: "proj-2", orgId: "org-1", name: "API", archived: false, canReadGit: true });
  const session3 = reconcileSession(session2, updatedPayload);
  const ctx3 = useMemoLike(() => ({ session: session3, refresh, logout }), [session3, refresh, logout]);
  assert.notEqual(ctx3, ctx1, "changed session produces a new context object");

  // Verify AuthBoundary.tsx wires reconcileSession, startSessionBootstrap, and useMemo for AuthContext.Provider.
  const source = readFileSync(new URL("./auth/AuthBoundary.tsx", import.meta.url), "utf8");
  assert.match(source, /startSessionBootstrap\(\)/);
  assert.match(source, /reconcileSession\(previous,\s*next\)/);
  assert.match(source, /useMemo<AuthContextValue \| null>/);
  assert.match(source, /<AuthContext\.Provider value=\{authContextValue\}>/);
});

test("usesWorkspaceLoadingShell matches workspace routes and excludes standalone/auth screens", () => {
  assert.equal(usesWorkspaceLoadingShell({ pathname: "/", search: "", hash: "#thread=b557ede5-c808-45e7-8295-1eaf54dfa895" }), true);
  assert.equal(usesWorkspaceLoadingShell({ pathname: "/threads/b557ede5-c808-45e7-8295-1eaf54dfa895", search: "", hash: "" }), true);
  assert.equal(usesWorkspaceLoadingShell({ pathname: "/", search: "", hash: "" }), true);
  assert.equal(usesWorkspaceLoadingShell({ pathname: "/", search: "", hash: "#knowledge" }), true);
  assert.equal(usesWorkspaceLoadingShell({ pathname: "/", search: "", hash: "#signals" }), true);
  assert.equal(usesWorkspaceLoadingShell({ pathname: "/", search: "", hash: "#releases" }), true);
  assert.equal(usesWorkspaceLoadingShell({ pathname: "/", search: "", hash: "#system" }), true);

  assert.equal(usesWorkspaceLoadingShell({ pathname: "/", search: "", hash: "#document=doc-1" }), false);
  assert.equal(usesWorkspaceLoadingShell({ pathname: "/", search: "", hash: "#decision=dec-1" }), false);
  assert.equal(usesWorkspaceLoadingShell({ pathname: "/", search: "", hash: "#email" }), false);
  assert.equal(usesWorkspaceLoadingShell({ pathname: "/", search: "", hash: "#chatLink=tok" }), false);
  assert.equal(usesWorkspaceLoadingShell({ pathname: "/", search: "", hash: "#dev/components" }), false);
  assert.equal(usesWorkspaceLoadingShell({ pathname: "/", search: "", hash: "#invite=tok" }), false);
  assert.equal(usesWorkspaceLoadingShell({ pathname: "/", search: "", hash: "#reset=tok" }), false);
  assert.equal(usesWorkspaceLoadingShell({ pathname: "/", search: "", hash: "#join=tok" }), false);
  assert.equal(usesWorkspaceLoadingShell({ pathname: "/", search: "?authRequest=1", hash: "" }), false);
  assert.equal(usesWorkspaceLoadingShell({ pathname: "/", search: "?mfa=1", hash: "" }), false);
  assert.equal(usesWorkspaceLoadingShell({ pathname: "/", search: "?identityError=denied", hash: "" }), false);
  assert.equal(usesWorkspaceLoadingShell({ pathname: "/agent-consent", search: "", hash: "" }), false);
  assert.equal(usesWorkspaceLoadingShell({ pathname: "/git-device", search: "", hash: "" }), false);
  assert.equal(usesWorkspaceLoadingShell(null), false);
});
