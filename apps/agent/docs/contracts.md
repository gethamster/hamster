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
tool. Verified channel membership and revocable automation grants determine its
authority; email sender text supplies neither.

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

New work uses `system_team_delegate` through Studio's `team.delegate` operation.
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

The broker persists an invocation, its owning conversation, and a lease before
native dispatch. Prewarming binds the original session before the input fence.
An expired lease can resume only a demonstrably unstarted stage after authority,
source, target, deadline and routine checks. Once the input fence is committed,
the dispatcher observes the original session instead of sending a replacement.
An exact recorded delivery identity can settle an uncertain response; unrelated
session activity cannot. Recovery preserves operation, attempt and budget
identities. Pausing a routine cancels its unfinished invocations durably.

Adam's transport command identity and channel stream delivery identity are
distinct. Keep both when the owning receipt supplies them; do not infer one
from the other. A retained terminal session may have released its continuation
hook. Its exact SDK ownership and terminal status can be observed without
reclaiming the address or sending input. Studio accepts that witness only for
the original, already confirmed dispatch after revalidating its authority.
Runtime termination alone leaves abstract work uncertain until its explicit
completion evidence is verified.

## Finding-triggered routines

A human proposal may request `trigger: {kind: "signals.finding.created.v1"}` with
routine intent and `agent.invoke`. It supplies no calendar fields, event cursor,
release identity, or execution principal. Studio freezes the owning work, Run,
verified release, sources and initial cursor before human authorization. Calendar
proposals retain their existing contract.

The native minute handler calls private `signals.ingest {limit:20}` before normal
work claims. Its response contains only scanned, queued, suppressed and deferred
counts. A ten-second ingestion timeout leaves ordinary claims available. Studio
reconciles committed owning events through its durable inbox and existing routine
occurrences; retries retain the original event, occurrence and invocation identities.
Signals' exact finding read and resolution read revalidate the owning record without
depending on the latest-200 list.

An admitted event permits investigation and feedback only within its approved
existing work and finding references. It cannot start another Run, broaden scope,
edit unrelated documents, contact people, accept a version, promote a release or
resolve a finding. Read-only proposals still prohibit feedback. Product acceptance,
promotion and verified finding resolution retain their separate authorities.

After an exact committed feedback operation changes the target version, the owning
application may allow only that invocation's bounded closing round and completion.
The original grant, audience, permission, expiry and budgets remain authoritative.
That phase admits no new sources or business tools. Native memory skips recall only
after fresh Studio context returns a grant and the exact finish/get capability
ceiling. It does not refresh the routine's original baseline for another event.

These interfaces require source and assembled-candidate qualification. A mock
event fixture is not evidence of a genuine production finding or a verified repair.

A browser question answer and an agent answer have distinct server-issued
origins. Agent answers require the actual owning question route to explicitly
permit nonhuman replies. An assignee or actor identifier alone cannot confer
human authority. Newly discovered retained Run questions are projected in the same
workspace response that obtains them.

## Personal protected sources

`protected_sources` lists only operator-configured sources currently readable by the
private root Chief. `protected_read {operationId, providerId}` binds the original
conversation/session, credential owner, resource versions, source closure and any
automation grant/invocation in Studio. It accepts no URL, credential-owner claim,
OAuth state, destination or service-principal override. Personal connectors currently
require a private audience containing only the credential owner; shared personal
credential delegation is intentionally unavailable.

The executing session retains its Studio service identity. Adam's scoped
`AuthorizationContext::new(..., Some(credential_owner))` supplies a separate user
principal to `broker_authorization`, whose encrypted vault is opened by `adam serve`.
The native SDK journals the original pending attempt and resumes its exact hook.
Because inline interruption removes the original tool call from model history, the
retried tool selects its immutable binding from SDK pending callback metadata
(name/attempt/hook), revalidates it through `outbound.resume`, and consumes that
original authorization result. Regenerated model operation IDs cannot create a
replacement connection during this continuation. A refused resumed read consumes
that exact callback without exchanging tokens or creating a replacement binding,
so a later explicit read is not pinned to stale denied/revoked metadata.
Studio privately captures the provider URL and hook, then substitutes an owner-only
Studio action URL. Generic history/stream events redact authorization URLs and hook
capabilities, including nested child events; broker errors never publish provider
bodies, OAuth state/codes or exchange URLs.

An authenticated, CSRF-protected owner response verifies the exact committed native
challenge before approving credential use. Exact response operations survive retries
and page reloads. Decline and unverified revocation settle the original native hook
with `access_denied`; completed protected access is revoked without creating new work.
`authorization.completed` records callback consumption and **does not prove token
exchange or protected access**. Only an approved, freshly authorized protected read
can create Studio's verified receipt. Source/policy/config changes, cancellation,
expired/revoked grants and changed session/audience deny cached access. The final
receipt repeats these checks before protected content reaches the model.

Synthetic qualification uses `evals/fixtures/synthetic_oauth_provider.py` only on
loopback. Its consent page, one-use code, S256 PKCE exchange and protected API are
real HTTP, but its identity/data are synthetic; it proves no GitHub, Slack, Google,
email or customer access. `cargo test --lib outbound_connections` checks this
transport and encrypted-vault owner isolation. Studio's ignored
`postgres_native_connection_owner_replay_source_and_revocation` uses an isolated
PostgreSQL schema, signed native requests, authenticated browser/CSRF requests and
explicitly mocked native history/callback transport. A real candidate browser/native
park-resume journey remains a separate acceptance gate.

For that gate, the installation owner starts the fixture with a private state path,
`--port 17525 --native-origin http://localhost:17511`, then configures one synthetic
source resource under the authorized private work. `STUDIO_OUTBOUND_PROVIDERS_JSON`
contains `id`, `label`, `organizationId`, `resourceId`, `resourceUrl` (`/resource`),
`authorizationOrigin` (fixture origin), `readUrl` (`/read`) and `synthetic:true`.
The owner assembles migration0024 and the coherent native/Studio/UI candidate;
existing running candidates must not be mutated by the fixture test. Ask the Chief
to read the configured source, observe the original `authorization.required`, click
Connect and allow synthetic read. Verify the same native session resumes, its
original tool call yields the marker, Studio first reports `verified:true`, and
provider metrics count one exchange/read. Repeat exact responses and callback,
then revoke and prove a cached read cannot increment the read count. Also decline
an independent pending attempt and confirm the original work settles without a
protected read. Record actual event/operation/binding/session IDs privately; do not
save tokens, OAuth URLs, hooks or worker transcripts in the repository.

## Retained execution ownership

An application upgrade keeps the retained runtime's URL, state and execution
profile available. Install the new package at a separate runtime URL and state
directory, then change Studio's default for new conversations. Existing
conversations continue using their stored URL and application revision. Do not
replace the retained runtime's revision map or replay messages into the new one.

Studio freezes each native invocation and routine's execution owner: runtime URL,
application ID/revision and execution namespace. An associated conversation
supplies its actual persisted owner. A legacy row without that association can
use only an explicit per-organization retained profile; it cannot inherit a
changed default. Routine occurrences copy the approved routine's owner.

Private broker assertions carry the listener's fixed runtime URL, application ID
and revision. Studio filters claims and direct lifecycle operations against the
stored owner before leases, dispatch, cancellation or budget effects. Returned
claims carry that owner; the native dispatcher verifies it before using its local
session endpoint. These fields are private transport metadata and are not model
arguments. Old broker binaries lacking these fields require explicit retained
profiles on Studio. Missing or foreign ownership fails closed.

The native listener needs an explicit public origin through `--public-url` or
`ADAM_PUBLIC_URL`, and a single package revision across its configured
organizations. SDK deployment compatibility alone does not establish Studio
application or runtime ownership. Parallel-runtime source/HTTP fixtures and a
live retained/new conversation canary are separate qualification gates.

## Organization protected sources

An operator-configured provider may declare `ownership:"organization"`; omitted
ownership remains personal. Existing `protected_sources` and
`protected_read {operationId,providerId}` use the same owning outbound operations.
The model never chooses a credential owner, URL, authorizer, audience or runtime.
A server-created organization connection freezes provider/source versions,
permitted actors and destination audience, policy revision, expiry and the
original five-field runtime owner. Scope expansion creates another administrator
approval; source read permission alone cannot grant credential use.

The binding returns `ownership`, `organizationConnectionId`, the original
`scope:"outbound-<binding UUID>"`, and the stable
`credentialScope:"outbound-org-<organization connection UUID>"`. Organization
`credentialOwnerId` names the organization. The native provider uses Adam's
`app_broker_authorization` and `ConnectionPrincipal::App`; the authenticated
administrator is recorded separately and never represented as the credential
owner. The original binding scope still identifies the pending tool/callback,
while eligible later bindings can reuse that App credential. Personal User vault
entries cannot satisfy an organization read.

The authenticated challenge shows the proposed source and audience. A current
`manage_org` administrator approves or revokes it after server-only verification
of the exact original committed challenge. No transcript, hook, OAuth state or
credential is published in the ordinary connection projection. Other recipients
can see permitted work without receiving an authorization URL. Subsequent reads
require both an approved grant and fresh actor/audience/source permission, with
the same runtime owner. Cached token retrieval, callback exchange, protected
requests and final publication all revalidate the original binding. Revocation
blocks token use and publication immediately; eviction is supplemental cleanup.

A cached organization read records an actual verified receipt against its grant;
it does not fabricate a new human approval or native authorization event.
Personal bindings retain their prior owner and per-binding approval requirements.
Slack and email are separate organization-channel connections and are deferred
until October4 by Andrew; this source-access contract does not configure them.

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
