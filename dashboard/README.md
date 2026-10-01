# System threads proof of concept

A monochrome, interactive thread workspace for shaping an idea, reviewing a prototype, and approving an exact revision. All replies, participants, execution, and releases are simulated. No model, deployment service, or assistant connector is called.

## Run

Requires Node.js 22.12+ and npm. From the repository root:

```sh
npm --prefix dashboard ci
npm --prefix dashboard run dev
```

Open http://127.0.0.1:8765. The inbox shows only the thread list. Choose **New thread**, describe an idea, and refine it in the conversation. **Review brief** opens a separate screen where **Agree & build prototype** starts the simulated delivery. Open the sample prototype, add and complete ideas, return to the conversation for feedback, then review and simulate a release. Conversation, brief, prototype, release review, assistant handoff, and people each have a focused screen with back navigation.

Threads start with just you. Use **People** to add a demo collaborator at any point and optionally ask them to approve releases. If a reviewer is assigned, select that participant on the release review screen to simulate their approval. Otherwise the owner can release. Type **@** in the conversation to mention someone already on the thread, or choose **Add someone…** to bring in a participant without losing the draft. Use arrow keys to choose, Enter to insert, and Escape to dismiss. Mentions are displayed in the saved conversation; the demo sends no notifications. A new feedback message increments the revision and invalidates the prior release review.

**Continue in assistant** copies only the shared brief, thread ID, revision, current step, and feedback for ChatGPT or Claude. This is a manual handoff concept: there is no synchronized connector and no private chat import. Return useful responses manually through the thread composer.

```sh
npm --prefix dashboard test
npm --prefix dashboard run build
npm --prefix dashboard run preview
```

The preview command serves the production build at the same address; stop the development server first. `scripts/check.sh` includes the dashboard tests and build. Tests cover search, immutable lifecycle transitions, exact-revision review, role restrictions, and malformed persistence.

## Scope and storage

Threads, messages, participants, revisions, and lifecycle state persist in this browser under `system-threads-workflow-v1` in localStorage. Version 2 snapshots use the existing storage key; older Individual/Team snapshots migrate to participants without losing history. Corrupt snapshots fall back to samples with a notice; unavailable storage retains session state with a warning. Clear that localStorage key to reset the demo. Up to 100 threads and 500 messages per thread are supported. Unsaved composer text and sample-app interactions survive switches between a thread’s focused screens, but are transient when leaving that thread or reloading.

The prototype is an interactive **ideas inbox template**, not generated implementation of the user's arbitrary brief. Feedback is recorded on the new revision, not implemented by an AI. Release evidence and role selection demonstrate the intended UX only. There is no authentication, authorization boundary, tenant sharing, live validation, or production deployment. A real backend must enforce permissions, durable job execution, audit history, revision binding, and verification gates.

## Components

React, TypeScript, Vite, and Tailwind CSS. Button, Input, Badge, and Separator are actual [shadcn/ui](https://ui.shadcn.com/docs/installation/vite) registry components installed with the official CLI. Their generated source is checked into `src/components/ui`; registry configuration is in `components.json`. shadcn/ui is [MIT licensed](https://github.com/shadcn-ui/ui/blob/main/LICENSE.md). Icon artwork comes from Lucide.

Sample source threads and tested filter helpers live in `src/threads.mjs`. The immutable lifecycle and validated snapshot format live in `src/workflow.mjs`.

### Workspace records

The left navigation separates Threads, Prototypes, Approvals, Releases, and
Artifacts into focused screens. Three additive demo threads demonstrate an ideas
inbox, searchable decision notebook, and project estimator. Prototype interactions
are local samples; they do not implement arbitrary prompts or send requests.

Agreeing a brief captures Discovery's brief, acceptance criteria, and delivery
plan. A prototype revision captures Delivery's implementation summary and
illustrative review checklist. Reviews reference that exact revision; new feedback
supersedes a pending review while retaining earlier snapshots. Simulated release
records retain the approved prototype and artifact references. The thread's
Journey & artifacts screen shows the same persisted history.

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
