import test from "node:test";
import assert from "node:assert/strict";
import {
  canonicalUrlForLegacyHash,
  changeUrl,
  effectiveHash,
  hashUrl,
  knowledgeUrl,
  parseCanonicalPath,
  settingsPathUrl,
  signalsUrl,
  threadUrl,
} from "./navigation.mjs";

const PROJECT = "6347876f-a50f-4660-8610-786d3694b582";
const TARGET = "63e03a8d-3ed2-4079-8e34-f91df3b53f2b";
const DOC = "24848b0a-7c3e-4d1a-9f12-111122223333";
// Not a Settings page. Filled in like the ids above, so the settings link check does not take it for a link.
const NO_SUCH_PAGE = "no-such-page";

test("parseCanonicalPath parses threads, changes, knowledge docs, and incidents", () => {
  assert.deepEqual(parseCanonicalPath(`/threads/${TARGET}`), {
    kind: "thread",
    thread: TARGET,
    doc: null,
  });
  assert.deepEqual(parseCanonicalPath(`/threads/${TARGET}/`, `?doc=${DOC}`), {
    kind: "thread",
    thread: TARGET,
    doc: DOC,
  });
  assert.deepEqual(parseCanonicalPath(`/projects/${PROJECT}/threads/${TARGET}`), {
    kind: "thread",
    project: PROJECT,
    thread: TARGET,
    doc: null,
  });
  assert.deepEqual(parseCanonicalPath(`/projects/${PROJECT}/threads/${TARGET}/`, `?doc=${DOC}`), {
    kind: "thread",
    project: PROJECT,
    thread: TARGET,
    doc: DOC,
  });
  assert.deepEqual(parseCanonicalPath(`/projects/${PROJECT}/threads/${TARGET}`, "?doc=not-a-uuid"), {
    kind: "thread",
    project: PROJECT,
    thread: TARGET,
    doc: null,
  });
  assert.deepEqual(parseCanonicalPath(`/projects/${PROJECT}/changes/submission:${TARGET}`, "?file=src/lib.rs"), {
    kind: "change",
    project: PROJECT,
    change: `submission:${TARGET}`,
    file: "src/lib.rs",
  });
  assert.deepEqual(parseCanonicalPath(`/projects/${PROJECT}/changes/submission%3A${TARGET}`), {
    kind: "change",
    project: PROJECT,
    change: `submission:${TARGET}`,
    file: null,
  });
  assert.deepEqual(parseCanonicalPath(`/projects/${PROJECT}/knowledge/${DOC}`, `?version=${TARGET}&q=unfurl&system=true`), {
    kind: "knowledge",
    project: PROJECT,
    doc: DOC,
    version: TARGET,
    q: "unfurl",
    standing: "",
    type: "",
    system: true,
  });
  assert.deepEqual(parseCanonicalPath(`/projects/${PROJECT}/incidents/${TARGET}`, "?service=api"), {
    kind: "incident",
    project: PROJECT,
    incident: TARGET,
    context: { service: "api" },
  });
  assert.equal(parseCanonicalPath("/threads/not-a-uuid"), null);
  assert.equal(parseCanonicalPath(`/projects/${PROJECT}/threads/not-a-uuid`), null);
  assert.equal(parseCanonicalPath(`/projects/not-a-uuid/threads/${TARGET}`), null);
  assert.equal(parseCanonicalPath(`/projects/${PROJECT}/changes/not-a-uuid`), null);
});

test("effectiveHash maps canonical paths to route hashes while preferring explicit hashes", () => {
  assert.equal(effectiveHash({ pathname: `/threads/${TARGET}`, search: "", hash: "" }), `#thread=${TARGET}`);
  assert.equal(
    effectiveHash({ pathname: `/projects/${PROJECT}/threads/${TARGET}`, search: "", hash: "" }),
    `#thread=${TARGET}`,
  );
  assert.equal(
    effectiveHash({ pathname: `/projects/${PROJECT}/threads/${TARGET}`, search: `?doc=${DOC}`, hash: "" }),
    `#thread=${TARGET}&doc=${DOC}`,
  );
  assert.equal(
    effectiveHash({ pathname: `/projects/${PROJECT}/changes/submission:${TARGET}`, search: "", hash: "" }),
    `#releases?project=${PROJECT}&change=submission%3A${TARGET}`,
  );
  assert.equal(
    effectiveHash({ pathname: `/projects/${PROJECT}/knowledge/${DOC}`, search: "", hash: "" }),
    `#knowledge&project=${PROJECT}&doc=${DOC}`,
  );
  assert.equal(
    effectiveHash({ pathname: `/projects/${PROJECT}/incidents/${TARGET}`, search: "", hash: "" }),
    `#signals&view=incidents&signal=${TARGET}&project=${PROJECT}`,
  );
  assert.equal(
    effectiveHash({ pathname: `/threads/${TARGET}`, search: "", hash: "#settings/agents" }),
    "#settings/agents",
  );
  assert.equal(
    effectiveHash({ pathname: `/projects/${PROJECT}/threads/${TARGET}`, search: "", hash: "#settings/agents" }),
    "#settings/agents",
  );
});

test("canonical URL builders emit path URLs on main app and fall back to hashes on test harnesses or non-UUIDs", () => {
  assert.equal(threadUrl({ thread: TARGET }, { pathname: "/" }), `/threads/${TARGET}`);
  assert.equal(threadUrl({ thread: TARGET, doc: DOC }, { pathname: "/" }), `/threads/${TARGET}?doc=${DOC}`);
  assert.equal(threadUrl({ thread: "activity-thread" }, { pathname: "/" }), "/#thread=activity-thread");
  assert.equal(
    changeUrl({ project: PROJECT, change: `submission:${TARGET}` }, { pathname: "/" }),
    `/projects/${PROJECT}/changes/submission:${TARGET}`,
  );
  assert.equal(
    changeUrl({ project: PROJECT, change: `submission:${TARGET}` }, { pathname: "/tests/managed-releases.html" }),
    `/tests/managed-releases.html#releases?project=${PROJECT}&change=submission%3A${TARGET}`,
  );
  assert.equal(
    knowledgeUrl({ project: PROJECT, doc: DOC }, { pathname: "/" }),
    `/projects/${PROJECT}/knowledge/${DOC}`,
  );
  assert.equal(
    signalsUrl("incidents", TARGET, { project: PROJECT }, { pathname: "/" }),
    `/projects/${PROJECT}/incidents/${TARGET}`,
  );
  assert.equal(hashUrl("#releases", { pathname: `/threads/${TARGET}` }), "/#releases");
  assert.equal(hashUrl("", { pathname: `/threads/${TARGET}` }), "/");
});

test("canonicalUrlForLegacyHash normalizes legacy fragment URLs to canonical paths", () => {
  assert.equal(
    canonicalUrlForLegacyHash({ pathname: "/", hash: `#thread=${TARGET}` }),
    `/threads/${TARGET}`,
  );
  assert.equal(
    canonicalUrlForLegacyHash({ pathname: "/", hash: `#releases?project=${PROJECT}&change=submission%3A${TARGET}` }),
    `/projects/${PROJECT}/changes/submission:${TARGET}`,
  );
  assert.equal(
    canonicalUrlForLegacyHash({ pathname: "/", hash: `#knowledge&project=${PROJECT}&doc=${DOC}` }),
    `/projects/${PROJECT}/knowledge/${DOC}`,
  );
  assert.equal(
    canonicalUrlForLegacyHash({ pathname: "/", hash: `#signals&view=incidents&signal=${TARGET}&project=${PROJECT}` }),
    `/projects/${PROJECT}/incidents/${TARGET}`,
  );
  assert.equal(canonicalUrlForLegacyHash({ pathname: "/", hash: "#thread=activity-thread" }), null);
  assert.equal(canonicalUrlForLegacyHash({ pathname: "/", hash: "#knowledge&project=foo&doc=bar" }), null);
  assert.equal(canonicalUrlForLegacyHash({ pathname: "/", hash: "#settings/agents" }), null);
});

test("settingsPathUrl moves a /settings path to its #settings address at the root", () => {
  const url = address => {
    const { pathname, search, hash } = new URL(address, "https://studio.example");
    return settingsPathUrl({ pathname, search, hash });
  };
  for (const [from, to] of [
    ["/settings", "/#settings"],
    ["/settings/", "/#settings"],
    ["/settings/agents", "/#settings/agents"],
    ["/settings/agents/", "/#settings/agents"],
    [`/settings/${NO_SUCH_PAGE}`, `/#settings/${NO_SUCH_PAGE}`],
    ["/settings/instance-inference?tab=models", "/#settings/instance-inference?tab=models"],
    ["/settings/web-search?control=a%26b", "/#settings/web-search?control=a%26b"],
    [`/settings/projects/${PROJECT}/source?export=github`, `/#settings/projects/${PROJECT}/source?export=github`],
    // Copied from the address bar before this was fixed.
    ["/settings#settings/profile", "/#settings/profile"],
    ["/settings/agents#settings/instance-inference?tab=models", "/#settings/instance-inference?tab=models"],
    ["/settings?identityConnected=1#settings/security", "/?identityConnected=1#settings/security"],
    // Sign-in reads its own parameters from the query.
    ["/settings/agents?sso=1&control=x", "/?sso=1#settings/agents?control=x"],
    // Never another origin.
    ["/settings//outside.test", "/#settings//outside.test"],
  ]) {
    assert.equal(url(from), to, from);
    assert.equal(new URL(to, "https://studio.example").origin, "https://studio.example");
  }
  for (const other of ["/", "/#settings/profile", "/settingsx", `/threads/${TARGET}#settings/profile`, "/tests/settings"]) {
    assert.equal(url(other), null, other);
  }
});
