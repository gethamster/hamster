# Studio web application

Studio's React frontend uses the owning Rust API for authenticated workspace
state, conversations, permissions, documents, reviews, and release decisions.
This directory is the product frontend, not the retired local dashboard demo.
The server's authorization and durable receipts remain authoritative.

## Development and checks

From the repository root:

```sh
npm --prefix apps/studio/web ci
npm --prefix apps/studio/web run dev
npm --prefix apps/studio/web test
npm --prefix apps/studio/web run build
```

Vite binds loopback port 8765. Configure the backend and private environment as
shown in [local setup](../docs/local.md). The build checks TypeScript before
producing the web assets served by Studio.

## State and operations

Authenticated requests use same-origin sessions; mutations carry the session's
CSRF token. Thread commands retain their operation identity after an uncertain
response. Browser preferences, pending commands, and drafts use the `studio`
storage namespace. Startup migrates recognized prior records and stops for
recovery when a safe migration cannot complete. Do not clear this state to hide
an unresolved command or failed upgrade.

The native System application coordinates work through Studio and runs in
OpenShell. Views of retained previews, accepted artifacts, and releases preserve
their original identities. A displayed lifecycle label does not authorize new
execution or replace an owning service receipt. See the
[application contract](../docs/implementation.md) and
[workflow protocol](../docs/agent-workflow-protocol.md).

## Interface components

Reuse the shared components, semantic style tokens, conversation composer,
version selection, and navigation interactions under `src`. Keep authority and
validation in the owning API, while presenting pending, unavailable, and denied
states accurately. A local UI test does not prove sign-in, tenant isolation,
model execution, sandbox execution, or a completed release.

## MCP Apps index

`#dev/components` shows the MCP Apps journey across channels: every card is drawn
by the real view bundle in an in-page MCP Apps host from the fixtures in
`src/mcp-apps/fixtures` (the card harness serves the same files). Clicking a card
opens its surface's states in place;
`#dev/components?surface=…&state=…&mode=…&theme=…&width=…` links to one,
and `?view=rules` shows the house rules. `src/mcp-apps-index.mjs` is the one
registry of surfaces, states, the journey, rules and deviations. The view must be
built (`npm run build`) for Studio to serve it.

Only members of an organization listed in the server's
`STUDIO_DESIGN_INDEX_ORGANIZATIONS` (a JSON array of organization ids) see it;
unset, nobody does, and a malformed list stops the server at startup. The list
only hides the page and is no access control: the page's bundle is public and
carries fixtures only.
