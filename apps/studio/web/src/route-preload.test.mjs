import test from "node:test";
import assert from "node:assert/strict";
import { resolveInitialRouteChunk } from "./route-preload.mjs";

const UUID = "11111111-1111-4111-8111-111111111111";
const UUID2 = "22222222-2222-4222-8222-222222222222";

test("canonical paths resolve to their target lazy route chunk", () => {
  assert.equal(resolveInitialRouteChunk({ pathname: `/threads/${UUID}`, search: "", hash: "" }), "thread-detail");
  assert.equal(resolveInitialRouteChunk({ pathname: `/threads/${UUID}`, search: `?doc=${UUID2}`, hash: "" }), "thread-detail");
  assert.equal(resolveInitialRouteChunk({ pathname: `/projects/${UUID}/changes/${UUID2}`, search: "", hash: "" }), "releases");
  assert.equal(resolveInitialRouteChunk({ pathname: `/projects/${UUID}/knowledge/${UUID2}`, search: "", hash: "" }), "knowledge");
  assert.equal(resolveInitialRouteChunk({ pathname: `/projects/${UUID}/incidents/${UUID2}`, search: "", hash: "" }), "signals");
});

test("hash routes resolve to their target lazy route chunk", () => {
  assert.equal(resolveInitialRouteChunk({ pathname: "/", search: "", hash: `#thread=${UUID}` }), "thread-detail");
  assert.equal(resolveInitialRouteChunk({ pathname: "/", search: "", hash: "#releases?project=p1" }), "releases");
  assert.equal(resolveInitialRouteChunk({ pathname: "/", search: "", hash: "#knowledge&project=p1" }), "knowledge");
  assert.equal(resolveInitialRouteChunk({ pathname: "/", search: "", hash: "#signals&view=incidents" }), "signals");
  assert.equal(resolveInitialRouteChunk({ pathname: "/", search: "", hash: "#system" }), "system");
  assert.equal(resolveInitialRouteChunk({ pathname: "/", search: "", hash: "#settings/appearance" }), "settings");
  assert.equal(resolveInitialRouteChunk({ pathname: "/", search: "", hash: "#document=doc-1" }), "shared-document");
  assert.equal(resolveInitialRouteChunk({ pathname: "/", search: "", hash: "#decision=dec-1" }), "decision-request");
  assert.equal(resolveInitialRouteChunk({ pathname: "/", search: "", hash: "#email" }), "email-confirmations");
  assert.equal(resolveInitialRouteChunk({ pathname: "/", search: "", hash: "#chatLink=tok" }), "chat-link");
  assert.equal(resolveInitialRouteChunk({ pathname: "/", search: "", hash: "#dev/components" }), "mcp-apps-index");
});

test("root preloads Chief while the explicit thread list and standalone OAuth routes need no chunk", () => {
  assert.equal(resolveInitialRouteChunk({ pathname: "/", search: "", hash: "" }), "system");
  assert.equal(resolveInitialRouteChunk({ pathname: "/agent-consent", search: "", hash: "" }), null);
  assert.equal(resolveInitialRouteChunk({ pathname: "/git-device", search: "", hash: "" }), null);
  assert.equal(resolveInitialRouteChunk({ pathname: "/", hash: "#threads" }), null);
  assert.equal(resolveInitialRouteChunk(null), null);
});
