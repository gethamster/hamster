# Native intelligence integration contract

The native application uses Studio's private owning-operation adapter:
`POST /internal/agent/conversations/{id}/operations` with `capability` and
`arguments`. A short-lived signed proof from the verified Adam session binds
organization, conversation, acting user, session and optional external grant.
The model cannot supply those claims. Studio derives the current project,
audience and policy revision and rechecks authorization on every operation.

`context` returns that execution context and the authored capability catalog.
Capability visibility aids routing; each owning operation still checks target
permissions, current versions, audience and applicable decision policy.

Mutations carry a stable `operationId`. Versioned edits include the observed
sequence or version. A timeout preserves that identity; retry reconciles its
existing receipt rather than dispatching replacement work. A native tool
approval cannot stand in for an assigned person's review of an immutable version.

Browser clients use the same operations through
`POST /api/v1/intelligence/operations`, authenticated by Studio's existing
session and CSRF checks. Background/channel brokers use a separate signed
service admission surface. This surface is not registered as a conversational
tool. Verified channel membership determines its authority; email sender text
does not.

The parallel integration team owns external-agent OAuth/MCP/plugin connections,
grant attenuation and migration 0013. Intelligence owns additive migrations0014-0022 for knowledge, coordination,
application affinity, guidance, human continuity, semantic retrieval, exact work
proposals, durable model-call accounting and external native session binding. Applied checksums remain immutable.
Generic Adam MCP exports remain reusable. System-specific adapters belong in
this application rather than the branch-agent example.

Existing conversations retain their application and runtime affinity. New
conversations select the qualified application without replaying old messages.
Organization-level conversations need no repository binding. Delivery selects
an explicitly authorized project when that operation requires one.

## Native delivery entrypoints

New work uses `create_thread` through Studio's `team.delegate` operation.
`create_thread` takes an optional `codingAgent` (`claude`, `codex` or `cursor`) when the
request names one; Studio echoes it in the receipt when it stored it. When the receipt
lacks it, the agent returns `codingAgentNote` so Chief tells the member the thread uses
their default.
The former native Run start, inspect, and question-answer shims are absent from
the catalog, and generic workspace actions do not expose Build. Studio rejects
fresh legacy Build commands before reservation, including maintenance dispatch.
Exact previously recorded commands may reconcile their original receipt;
historical Run, preview, and release reads retain their original identities.
`system_checkpoint_evidence` remains a scoped evidence read.

## Native execution and recovery

Native HTTP handlers require Adam to supply the callback's route channel name.
The application checks the exact route before dispatching; an absent channel
name is an admission failure, not a reason to remove the check. Model execution
wrapping and route metadata require the coordinated Adam candidate currently
pinned by this application's Cargo lockfile.

Native MCP lifecycle calls, including keyed start replay, require the original
Studio binding's application revision to match this runtime's installation-supplied
`ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON` entry for the verified organization.
The same mapping authorizes native admission and signed conversation requests.
Missing or changed revisions fail closed before SDK execution and publication;
existing roots continue through their originating runtime and configuration.

A browser question answer and an agent answer have distinct server-issued
origins. Agent answers require the actual owning question route to explicitly
permit nonhuman replies. An assignee or actor identifier alone cannot confer
human authority. Newly discovered retained Run questions are projected in the same
workspace response that obtains them.

Before it applies the bounded delivery limit, email outbox recovery skips
envelopes with an older organization policy revision, an ended conversation
session, an actor who is no longer a valid member, a connection now configured
for another resource or mailbox, a thread binding no longer live for the actor,
or a revoked confirmed email binding. Recovery checks every other refusal only
per envelope, so such an envelope still takes a slot in the batch: source
revalidation, another thread of the conversation, comment or read
authorization, and an audience change. Recovery never resends an envelope
stamped with an older policy revision. The revision only goes up, so no runtime
can lease such an envelope again. When it has no live lease, recovery marks it
`suppressed` with `suppressedReason` `policy-revision-changed` and
`deliveryConfirmed` false. It keeps the attempts and any earlier receipt. A
runtime can have sent the email under an earlier lease, so this state does not
prove that no email went out.
Current authorization, session, owner, and lease checks still run on each
selected envelope before it is leased.

## Retained execution ownership

An application upgrade keeps the retained runtime's URL, state and execution
profile available. Install the new package at a separate runtime URL and state
directory, then change Studio's default for new conversations. Existing
conversations continue using their stored URL and application revision. Do not
replace the retained runtime's revision map or replay messages into the new one.

Studio freezes each conversation's execution owner: runtime URL, application
ID/revision and execution namespace. A legacy row without a persisted owner can
use only an explicit per-organization retained profile; it cannot inherit a
changed default.

Private broker assertions carry the listener's fixed runtime URL, application ID
and revision. Studio checks channel admissions against the stored owner before
dispatch or budget effects. An accepted admission carries that owner; the native
channel verifies it before using its local session endpoint. These fields are private transport metadata and are not model
arguments. Old broker binaries lacking these fields require explicit retained
profiles on Studio. Missing or foreign ownership fails closed.

The native listener needs an explicit public origin through `--public-url` or
`ADAM_PUBLIC_URL`, and a single package revision across its configured
organizations. SDK deployment compatibility alone does not establish Studio
application or runtime ownership. Parallel-runtime source/HTTP fixtures and a
live retained/new conversation canary are separate qualification gates.

## Studio integration identity rollout

New assertions use issuer `studio`, audience `adam-studio`, header
`x-studio-assertion`, and principal `studio:<organization>:<conversation>`.
The agent uses `studio-service` and `studio_*` attributes, tools audience
`studio-tools`, broker audience `studio-broker`, `ADAM_STUDIO_*` configuration,
`OPENROUTER_API_KEY` or `TUARA_API_KEY` for the corresponding native router, and
execution profile `studio`. In OpenShell those environment values are provider
placeholders; the gateway holds the actual keys.

Upgrade the Studio service, agent package, and installation configuration together.
Legacy network assertions are rejected. Installation converts the historical
`STUDIO_TUARA_API_KEY` and `FOUNDRY_TUARA_API_KEY` input names to
`TUARA_API_KEY`, rejecting conflicting values. Superseded executables retain
their original environment until their sessions finish. Persisted `studio` execution profiles map to the same Studio
execution configuration. New packages default to `studio`. Persisted authentication
contexts are used as stored; current code does not rewrite Studio identities into Studio identities.
An active turn's original authority remains unchanged. Settle active turns before
a coordinated identity namespace cutover and obtain fresh canonical Studio
assertions for new turns. Do not rewrite stored active-turn identities to bypass
that boundary. Public infrastructure project and service-account names remain
unchanged.
