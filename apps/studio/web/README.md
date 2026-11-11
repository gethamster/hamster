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

## User journeys (`#dev/components`)

`#dev/components` shows the selected journey from `src/flows` as one artboard on a pannable,
zoomable canvas. The artboard index focuses a journey and preserves the selection
in its URL; the client dropdown shows our journey or one platform's recordings, and
the layer switch lays our journey over them. Journeys and evals share a title above
the artboard and a scenario column on the left. Journey steps also show their own
Given/When/Then scenario below each preview.
Each journey step shows real Studio screens, MCP cards, our own pages drawn from
their source, or what must be true; a platform shows what was recorded there.
Select a step title to inspect it, move with the arrow keys, and expand its scenario
details. Each step's mark carries where it comes from in its accessible label and tooltip.

The Brand tab shows the typography and surface tokens from
[Hamster's brand guidelines](https://brand.tryhamster.com), with the spacing roles
used by the journey canvas. The bundled Agrandir face is from the brand site's
`assets/fonts/ag.woff2`. Components contains the Studio controls, bot capabilities,
card vocabulary, and every MCP card state.

`?flow=…&step=…`, `?platform=…`, `?splices=1`, `?view=web`, `?view=mcp`, and `?view=brand` link to a
view. Flow JSON holds our journey's Given/When/Then scenarios beside their screens.
Run `npm run build` in this directory before `npm run dev` or
`npm run test:dev-components`: local development cards require the built view.
Vite serves its real renderer from `dist/chatgpt/<version>/view.js` and `view.css`,
using `chatgpt-view-version`, rather than forwarding these two asset requests to
the backend. A missing asset returns 404 with the build instruction.
The renderer displays authored fixtures, not live backend delivery.
The build also produces the view served by Studio. `npm run test:dev-components`
checks the canvas, step navigation, real card content, each platform's recordings,
and brand tab in Chrome.

The Evals section reads the BDD scenarios from `../docs/collaboration-eval-contracts.md`
and their recorded statuses from `../evals/collaboration/results.md`. Each scenario
opens as an artboard, and `?view=evals&eval=COL-01` restores its selection. Its
scenario includes the expected outcome and required evidence once, followed by
the recorded result. Evidence is presented as text.

Flow 13 (`src/flows/13-invite.json`) illustrates the `INV-nn` invitation contracts
in `../docs/invite-eval-contracts.md`, as flows 7–12 illustrate `COL-nn`.
Their ledger is `../evals/invite/results.md`; every invitation rule is **Not run**
and has no recorded evidence.

Flows 14–17 illustrate the learning contracts in
`../docs/learning-eval-contracts.md`. Their status comes from
`../evals/learning/results.md`. The examples show private memory recall, scheduled
dreaming, project vocabulary, Knowledge documents and accepted lessons through
connected-client conversations. Expand **MCP calls** to see the example tool
sequence. Studio Knowledge fixtures show the underlying records and the
vocabulary actions that happen in Studio.

Flow 18 (`src/flows/18-team.json`) contains two authored conversations for
`TEAM-01` and `TEAM-02`, defined in `../docs/team-eval-contracts.md` with their
ledger in `../evals/team/results.md`. Both are **NOT RUN**, with no live evidence.
The member tools are source-supported at `oss-dashboard@5bf62160ed33b7f4e4325c89e6c9c8bd58c5ea14`,
but are not deployed on hosted `cb271135`.

Any signed-in person can open it by its link; no navigation leads to it.
