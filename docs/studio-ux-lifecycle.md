# Studio lifecycle UX and integration handoff

Studio keeps shared work, artifacts, reviews, previews, and releases connected
through their owning threads and exact revisions. Its frontend lives in
`apps/studio/web`; its Rust server in `apps/studio/server` owns identity,
authorization, product records, and durable commands. The same owning objects connect the browser and native agent.

Chief, implemented in `apps/agent` with the Adam SDK, coordinates work through
Studio's authorized interfaces. Upstream runtime services contribute evidence
and durable operations; their names do not define separate product navigation.

Chief chats are private to their creator. Shared team work lives in threads, where
thread permissions govern participation. Starting a Chief chat does not offer a
separate organization-wide conversation mode.

## Jobs and ownership

| Job | Studio surface | Owning operation or service |
| --- | --- | --- |
| Agree an outcome | Shared thread and versioned documents | Studio owns shared objects, Yjs edits, checkpoints, and permissions |
| Resolve a question | Assigned decision and contextual discussion | Studio owns the authorized response; the native agent coordinates continuation |
| Build and revise | Work progress and revision context | Chief delegates native System work in OpenShell; historical Run reads and exact recorded requests retain their existing receipts |
| Inspect a revision | Preview and its associated evidence | Releases owns preview records; the configured sandbox provides the running artifact |
| Review exact content | Document review and comments | Studio binds the authorized actor and decision to immutable content |
| Release accepted work | Acceptance, release policy, and progress | Studio owns human authority; Releases verifies and promotes the accepted checkpoint and digest |
| Investigate a finding | Finding and related work | Signals owns findings; authorized follow-up work uses the normal delivery path |
| Confirm completion | Verified release and receipt | Releases supplies canonical promotion and verification evidence |

## API and identity boundaries

The browser uses Studio's `/api/v1` interfaces. Thread mutations enter through
`POST /api/v1/threads/:id/commands` with a stable operation identity and applicable
version checks. Documents use the owning synchronization and checkpoint paths;
reviews and external decisions retain their distinct authorization and immutable
content checks. See the [implementation contract](../apps/studio/docs/implementation.md)
and [agent workflow protocol](../apps/studio/docs/agent-workflow-protocol.md)
for current routes, payloads, and authority.

External agents reach those owning operations through the authenticated Adam
adapter. They do not receive direct database access or acquire authority from
model-generated narrative. Studio's current member and resource permissions
apply to both browser and agent actions. The [integration brief](agent-integrations.md)
records transport, grant, private-invocation, and qualification boundaries.

A review refers to an actor and exact content version. A preview refers to its
checkpoint, instance, and image digest. A release retains the accepted version,
commit, expected main head, and promoted digest. Replaying a command must recover
its durable receipt; an older event must not advance a newer revision.
Approval does not establish deployment, and deployment does not establish a
successful verification. Preserve earlier decisions and failure evidence across
revisions and retries.

## Qualification

The former dashboard lifecycle fixtures and `system-web` host are retired.
Their simulated progress, fixed owner identity, browser-local workspace, and
Calculator transitions do not establish Studio behavior or deployment receipts.
Use Studio's [runtime runbook](../apps/studio/docs/local-runtime.md) and owning
API tests for current application qualification.

Exercise an authorized question and answer, revision-specific preview, immutable
review, stale-decision rejection, accepted release, failure recovery, and verified
completion. Refresh and reconnect while operations are pending, then verify that
thread identity, attribution, revisions, decisions, and receipts remain coherent.
Test denied membership and cross-project access as well as successful actions.
Evaluate the actual browser at narrow and full widths with the shared interaction
components; no desktop application is implied by the source consolidation.

Consult [local operations](local.md), [agent qualification](agent-integrations.md),
and [readiness](readiness.md) for actual evidence and outstanding gates. Importing
Studio and the native agent into System does not update running installations or
turn earlier fixture results into current source qualification. Product promotion
continues through Releases' accepted-checkpoint and digest flow, independent of
GitHub-triggered deployment.
