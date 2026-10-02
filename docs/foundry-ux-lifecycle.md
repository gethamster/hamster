# Foundry lifecycle UX and integration handoff

The UX keeps one contextual thread for each artifact, prototype, and release across revisions. Chief is the user-facing coordinator backed by Adam. Internal services contribute events and evidence; they do not require separate navigation surfaces.

## Jobs and ownership

| Job | UX entry point | Integration owner |
| --- | --- | --- |
| Agree the outcome and acceptance criteria | Versioned artifacts and their threads | Adam |
| Resolve a delivery question | Contextual question; recipient's Needs you | Adam routes by responsibility, with owner fallback; Horde resumes affected work |
| Build and revise | Prototype changes and version picker | Horde owns the Run and durable WALGIT branch |
| Try a specific revision | Preview panel and new-tab action | Sandboxes supplies revision-bound readiness and preview identity |
| Review exact content | Top-toolbar review pills and comments | Adam records actor and immutable version; Horde consumes feedback |
| Release accepted work | Release policy and progress | Releases verifies accepted commit, expected main head, and image digest |
| Detect and repair a failure | Contextual finding and evidence | Signals detects; Horde remediates within agreed scope |
| Confirm completion | Verified release and smoke evidence | Releases and Signals provide authoritative receipts |

## Identity and event handoff

Every event needs a stable event ID and timestamp for replay/deduplication. Carry the root thread, contextual object, version, and Run identities. A version references an immutable commit; previews also identify their instance and image digest. Releases reference the accepted version, exact commit, expected main head, and promoted digest. Reviews reference actor and exact content version, not just a mutable thread. Findings reference the affected version, stage, evidence, and any remediation Run/version.

The UI must not infer successful deployment from approval, successful smoke testing from deployment, or approval of new content from an older review. A revision preserves earlier reviews and evidence. New required decisions apply to the new version only.

## Interactions and states

- Questions: open, answered; route/reassign to a team member. Store the answer and actor. Only dependent work waits. Scope or risk changes require a question before remediation proceeds.
- Previews: preparing, ready, updating, failed. Checks and diagnostics stay with their version. Viewing an old version must never silently show the current app as that old preview.
- Reviews: approve or request changes, with comments; withdraw or replace one's own decision. Historical decisions remain auditable. Other people's decisions are read-only.
- Findings: open and resolved with evidence/resolution. Delivery, preview, and release findings share the same presentation. A repair is not verified merely because a worker finished.
- Release: awaiting approval, held or ready when configured, deploying, verifying, verified, recovery required. Automatic release is the default after required approval and checks. Hold and manual release are explicit alternatives.
- Recovery: keep failed smoke evidence visible and route scoped repair. Show rollback only when the configured backend policy supports it; there is no assumed universal rollback API.
- Retries: use stable command/event IDs. Disable pending duplicate actions; report errors at the affected action and preserve user input. Reconciliation must tolerate repeated and out-of-order service events without advancing a newer version from an older receipt.

## Local implementation boundary

The dashboard lifecycle model and Calculator fixtures exercise these interactions locally and persist alongside existing workspace data. They do not call Adam, Horde, Sandboxes, Releases, Signals, or WALGIT. Local transitions are not deployment receipts. Backend integration must replace fixture progress with authenticated, authorized events and enforce identity/version checks on the server.

Use `docs/local-progress.md` for current system integration evidence. This document specifies UX requirements, not a claim of service readiness. Product release continues through Releases' accepted-commit/digest flow, without a GitHub PR promotion gate.

## Acceptance walkthrough

Route a Calculator question to Sam, answer it, inspect a failed preview and its evidence, create a scoped revision, and review its exact version. Confirm that stale approvals cannot satisfy the new revision. Exercise automatic release, held/manual alternatives, smoke failure and recovery, then verified completion. Refresh during each state; history, drafts, assignments, versions, and selected context must remain coherent. Test narrow panels and mobile as well as the full-width workspace.

## Fixture entry points and verification

`lifecycleFor` supplies backward-compatible local state. `calculatorLifecycleScenario` provides question, preview-failure, held, and recovery fixtures for integration tests. `advanceLocalLifecycle` supplies deterministic, deduplicated receipts for the bundled Calculator scenario only. Each retry uses a separate attempt identity. An arbitrary revision request remains preparing; it does not claim that generated code or checks have run.

Artifact review journals retain requests, decisions, changed decisions, cancellation, and withdrawal. Selected artifact/prototype versions persist per browser tab across refresh. Historical preview versions retain their checks and evidence; the current bundled app is never substituted for an unavailable historical sandbox.

The local UI fixes its identity to the owner. Teammate answers and approvals enter through fixtures or future service events, not a “review as” control. Production integration must provide authenticated actor identity and recipient-specific queries rather than trusting browser-provided actor IDs.

## Primary artifacts and the thread home

The Brief is the thread's home document. Brief, Spec, and Plan are semantic artifact roles, mapped locally to the existing `brief`, `criteria`, and `plan` kinds. Renaming a document does not change its role. Spec and Plan appear only when records exist; supporting artifacts remain in the artifact browser. These shortcuts open the same contextual document routes, editor, version picker, and review controls as other artifacts.

New threads start with a persistent Brief containing the initial idea. Existing threads without one gain it on restoration. Building preserves that identity and uses the current Brief draft/body; discovery discussion appends to its draft without overwriting rich content. The existing discovery flow limits the agreed brief to 4,000 characters and reports an error before building if an edited document exceeds that limit. Earlier document versions and reviews remain intact. Fresh root navigation opens the Brief, while saved tab navigation and explicit artifact, prototype, and release routes retain their context.

When fork/merge services are connected, carry source thread, artifact, and exact version identities forward. Reconcile changed primary documents as new versions rather than replacing earlier decisions. No new fork/merge service or UI is implemented here. Release integration must retain exact primary artifact versions alongside its existing commit/digest references.

## Shared thread hierarchy

Organizational grouping is Goal → Initiative → Brief/work. Every node is a thread with its own discussion and workflow/artifact ownership. There is no project container or separate strategy level. Any kind can remain standalone; a goal can parent initiatives, and an initiative can parent work threads. Changing type or parent must preserve a valid hierarchy and reject missing parents, self-parenting, and cycles.

The workflow thread stores its organizational type and parent thread identity separately from the contextual conversation graph. That graph's `ownerId` and `parentId` continue to represent a workflow owner's artifact/prototype/release discussions. Grouping a work thread never rewrites those addresses or moves its Brief, Spec, Plan, drafts, reviews, or versions. Navigation combines these relationships for up/down movement, without persisting the combined view as ownership data.

Type and parent choices are workspace data, not personal list preferences. The local frontend persists them with the workspace snapshot and includes them in its backup; this does not provide server-backed team synchronization. Integration must enforce the same constraints centrally and authorize workspace-wide reparenting. Older snapshots without hierarchy metadata restore as standalone work threads.
