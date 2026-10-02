# System threads proof of concept

A monochrome, interactive thread workspace for shaping an idea, reviewing a prototype, and approving an exact revision. All replies, participants, execution, and releases are simulated. No model, deployment service, or assistant connector is called.

## Run

Development requires Bun 1.3.14 (pinned in `package.json`). From the repository root:

```sh
bun install --cwd dashboard --frozen-lockfile
bun run --cwd dashboard dev
```

Open http://127.0.0.1:8765. Choose **New thread** and describe the work. Each thread has Discussion, Artifacts, Prototype, and Release views. Add people at any point and use **@** in discussion to mention them. **Links** stores references to designs, branches, prototypes, and documents; these are context links, not authenticated integrations.

Create an artifact with a title, content, and named approver. It appears in the thread’s work panel and gets its own contextual conversation. The artifact browser shows file icons and titles; opening a file shows its editable document and contextual conversation. The shared Tiptap editor supports headings, formatting, lists, tasks, links, tables, and undo/redo. Formatting floats beside selected text; document content scrolls separately from the approval controls. Document edits persist locally as drafts; requesting approval creates a new immutable artifact snapshot so existing approvals and release evidence retain their original content. This prototype does not provide real-time collaborative document editing or Google Docs/Notion synchronization. Approval uses the fixed current user in this local prototype; an artifact assigned to someone else shows who is being waited on. Prototype setup supports a new or existing app, optional repository context, and an interactive sample. **Changes** leads with behavior summaries; each summary has collapsed file headers that reveal the relevant local sample source and line numbers. Recorded feedback remains separate from implemented behavior. It does not claim a generated branch diff. Switching views preserves the running preview; Refresh resets it. People supports direct mentions and adding local participants; Links uses source-specific rows with an inline add form. Release groups the version, approvers, decision action, and supporting evidence. It can require both the owner and a selected teammate; approvals bind to the current revision, and feedback invalidates them.

The **Copy prompt** icon provides a manual context handoff, including that conversation’s messages. There is no synchronized assistant connector or private chat import. Participants and platform actions are local simulations.

```sh
bun run --cwd dashboard lint
bun run --cwd dashboard test
bun run --cwd dashboard build
```

`scripts/check.sh` runs Oxlint, dashboard tests, and the production build, which
includes strict TypeScript checking. `bun run --cwd dashboard typecheck` checks
types independently. Tests cover search, immutable lifecycle transitions,
exact-revision review, role restrictions, and malformed persistence. The Vite
development server runs on Bun; `preview` is available only for local build inspection.

## Serve the production build

The `system-web` Rust service serves `dist` directly. Stop the development server
first if it uses the same port:

```sh
bun run --cwd dashboard build
cargo build --locked --release --bin system-web
./target/release/system-web --assets dashboard/dist --bind 127.0.0.1:8765
```

Only the Rust binary and the built `dist` directory are needed at runtime. The
service serves HTML, JavaScript, CSS, and fonts, supports gzip and HEAD requests,
and caches fingerprinted assets. HTML is revalidated. Missing assets and API
paths return 404; the dashboard uses URL fragments for navigation. Source files
are not served. An absent or invalid build prevents startup.

This changes hosting only. The dashboard still uses browser-local simulated
data; the service does not implement or proxy Discovery, Delivery, or Releases
APIs. Its router can be composed with authenticated Rust API routes later.

### Container and private deployment

Build and verify the production image from the repository root:

```sh
docker build -f containers/web/Dockerfile -t system-web:validation .
python3 scripts/check-web-image.py system-web:validation
```

The build stages use digest-pinned Bun and Rust images. The final image contains
the Rust binary and frontend files on Debian slim, runs as UID 10001, and has no
Node, npm, Bun, or build toolchain. The smoke check starts that image with a
read-only filesystem and checks HTTP behavior and the absence of those tools.

`compose/web.yaml` deploys an already published and verified image. Set
`SYSTEM_WEB_REPOSITORY` to its registry/repository and `SYSTEM_WEB_DIGEST` to its
64-character SHA-256 digest without the `sha256:` prefix, then run:

```sh
docker compose -f compose/web.yaml up -d --no-build
```

The service is reachable only at `http://127.0.0.1:8765` on the Docker host. The
deployment uses a read-only filesystem and drops Linux capabilities. No public
ingress or existing installation is changed. Public hosting requires the
existing OIDC boundary and the gates in `docs/readiness.md`. System has no
dashboard registry publication target configured; the local validation image
is not a published release, and this recipe does not invent one.

## Scope and storage

Threads, messages, participants, revisions, and lifecycle state persist in this browser under `system-threads-workflow-v1` in localStorage. Older snapshots use the same storage key and migrate to participants without losing history. Unreadable snapshots pause saving and offer recovery; unavailable storage retains session state with a warning. Export a backup before deliberately resetting a demo. Up to 100 threads and 500 messages per thread are supported. Unsaved composer text and sample-app interactions survive switches between a thread’s focused screens, and drafts, selected artifact revisions, and scroll positions survive navigation and reload in the same browser session.

The prototype is an interactive **ideas inbox template**, not generated implementation of the user's arbitrary brief. Feedback is recorded on the new revision, not implemented by an AI. Release evidence demonstrates the intended UX only. There is no authentication, authorization boundary, tenant sharing, live validation, or production deployment. A real backend must enforce permissions, durable job execution, audit history, revision binding, and verification gates.

## Components

Workspace colours reuse Hamster Studio’s `apps/web/styles/shadcn-ui.css` palette:
warm stone in light mode and achromatic neutrals in dark mode. Foundry maps these
tokens to solid canvas, navigation, page, panel, and control surfaces. Shared text
and border tokens follow the same theme; layered backgrounds do not depend on
alpha compositing. The sample app keeps its own palette.

React, TypeScript, Vite, and Tailwind CSS. Button, Input, Badge, and Separator are actual [shadcn/ui](https://ui.shadcn.com/docs/installation/vite) registry components installed with the official CLI. Their generated source is checked into `src/components/ui`; registry configuration is in `components.json`. shadcn/ui is [MIT licensed](https://github.com/shadcn-ui/ui/blob/main/LICENSE.md). Icon artwork comes from Lucide.

Shared UI components in `src/components/` define a consistent page shell, headers and action slots,
search fields, pill tabs, workspace navigation, chat composers, and message
bubbles. Screens supply content and callbacks rather than duplicating these
layouts. ChatComposer accepts textarea props/ref and a suggestions slot so
thread mentions and the persistent System conversation use the same input. The composer
starts as a compact pill and grows with the draft. Its optional add menu exposes
existing thread actions for people and links. Enter sends, Shift+Enter inserts a
line break, and mention selection takes precedence over sending.

Thread workspaces keep Chat and the selected work page as whole movable panes.
The interaction follows the Claude desktop Plan panel observed on October 1, 2026:
full-height bordered tiles, a centered horizontal handle revealed on hover or
focus, and docking beside or above/below chat. The observed perpendicular-key
preview uses a thin destination-edge line with Enter to commit and Escape to
cancel. Titles, tabs, messages, and inputs
stay together inside their pane. The work panel’s compact icon toolbar switches between Artifacts, Prototype,
or Release; its close button returns to chat alone. The layout persists in this browser. Drag the
menu's compact right-edge handle left to collapse it or right to reopen it.
The handle appears on hover or keyboard focus; a click also toggles the menu.
The width tracks the pointer and eases to its final position on release; clicking
the collapsed logo also reopens it.
The logo shows an open-menu icon on hover or keyboard focus. Menu state also
persists locally.

Sample source threads and tested filter helpers live in `src/threads.mjs`. The immutable lifecycle and validated snapshot format live in `src/workflow.mjs`.

### Workspace records

The left navigation has System, a Threads button that opens the thread list, a separate new-thread plus button, and pinned threads. On mobile, a compact header keeps the logo and new-thread action visible; a hamburger opens the same navigation and pinned threads. System opens one persistent primary-agent conversation, separate from work threads. Its local demo replies do not call a model or act on work. Messages and drafts persist under `system-primary-conversation-v1`; unreadable data is preserved and saving pauses. Only threads can be pinned for direct access, including the contextual threads for documents, prototypes, and releases. Legacy object pins remain saved but are hidden from navigation. Additive demo threads demonstrate a calculator, ideas
inbox, searchable decision notebook, and project estimator. The calculator sits
on a distinct blue app-preview background, separate from System controls. Prototype interactions
are local samples; they do not implement arbitrary prompts or send requests.

Agreeing a brief captures Discovery's brief, acceptance criteria, and delivery
plan. A prototype revision captures Delivery's implementation summary and
illustrative review checklist. Reviews reference that exact revision; new feedback
supersedes a pending review while retaining earlier snapshots. Simulated release
records retain the approved prototype and artifact references. The thread's
history and Artifacts views expose the same persisted records.

Storage schema v3 migrates v1/v2 conversations and participants without replacing
them. Legacy artifact snapshots are explicitly marked as reconstructed from saved
demo state; unknown historical approval identity is not presented as real evidence.
Fixed example IDs ensure examples are added once without overwriting existing
threads. All records remain simulated and local to the browser. No production CI,
deployment, invitation, approval service, or assistant connector is invoked.

Before migration, the exact existing storage string is preserved under
`system-threads-workflow-v1:before-workspace-v3`. Unreadable storage pauses saving
and presents explicit export, backup import, or new-demo recovery actions; it is
never silently replaced with fixtures. Explicit replacement keeps an additional
recovery copy. Each save rechecks existing raw storage for unreadable changes.
An early development v3 migration is also recognized and repaired without
inventing historical approvals or dropping its original conversations.

### Contextual threads

Artifacts, prototypes, and releases have separate conversations with stable identities across revisions. Opening an object shows its chat beside the work panel. The parent arrow moves up one level; the sub-thread icon lists immediate children and creates a child with an optional focused handoff. Objects created while inside a child belong to that child. Existing objects retain their parent. Pins and URL fragments open conversations directly; the default Needs you list includes pending object approvals and incoming messages.

Thread messages are not automatically copied into descendants. The message-level Send to thread action delivers editable text to another conversation, with clickable source/destination links and an idempotent delivery ID. It does not change workflow state, generate a response, or approve a release. The root transcript merges workflow updates and addressed messages in arrival order. The System conversation remains separate.

Conversation ancestry, messages, and stable object references persist under `foundry-conversations-v1`; malformed existing data is preserved rather than overwritten. Generated artifact kinds share a conversation across revisions, while custom artifacts use their own identity. Historical artifact selection is kept separately from conversation identity. This remains a local interaction prototype, not a live multi-agent message transport.

Released versions retain both approval identities and show a Signals section. Observations are entered by the user and persisted against the exact release/revision; no live telemetry is generated. Starting a follow-up creates a child discussion with the observation and release version as context. This remains a local lifecycle prototype, not an actual deployment or Signals service integration.
