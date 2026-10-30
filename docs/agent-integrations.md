# Work brief: bring your own agent to System

Status: Foundry connection, authorization, and external-decision source published; Adam SDK/CLI `v0.1.13` published and artifact-verified. Installed Claude delivery continuation passes locally through acceptance and a verified release, with authenticated browser links for human decisions. Production sign-in, embedded host controls, and other hosts require separate qualification. Baseline reviewed October 3, 2026. This brief and the
[marketing website brief](marketing-website.md) define coordinated work; their
publication does not complete the implementation milestones below.

## Outcome and product direction

A person connects their existing primary agent to their organization's System
instance and completes the delivery workflow from that agent's interface.
Teammates can use Claude, OpenAI agents, Grok, or another compatible client on
the same work, and change providers without losing System history.

System turns discussion, refinement, and team alignment into built artifacts
and verified releases. The organization's instance owns the durable knowledge
graph, workflows, Git source, build pipeline, artifacts, and release history.
The product direction supports self-hosted and managed instances, frontier
models and open-weight execution. These options require their own qualification;
they are not inferred from MCP support or from a successful local deployment.

## Current implementation and ownership baseline

The human application is Studio, developed in [`apps/studio`](../apps/studio/README.md).
Its browser source lives in `apps/studio/web` and its owning Rust API in
`apps/studio/server`. Studio owns Google authentication, PostgreSQL product
state, Casbin resource authorization, shared threads, OKF filesystem knowledge
at exact revisions (ADR 0007), durable command receipts, and the backend delivery
interface. The [implementation contract](../apps/studio/docs/implementation.md)
and [local runtime runbook](../apps/studio/docs/local-runtime.md) document those
boundaries. The native application is developed in
[`apps/agent`](../apps/agent/README.md) and retains its separate package and
execution identity; both applications now belong to System's source repository.

Studio imports Foundry main at `6a7f76f2fb5d143ec1d36aa9a6c1d3ead63a4962`;
the [import record](../apps/studio/source-import.json) records source paths,
reviewed additions, and content hashes. The native application's
[import record](../apps/agent/source-import.json) records its corresponding
source history. Existing `foundry` installation scopes, executable and
`FOUNDRY_*` configuration remain compatible. References to Foundry in the
qualification history below identify the application and source revisions
actually tested; renaming its product surface does not extend that evidence.
Source consolidation does not cut over a running installation. Preserve its
settings, shared work, preview/release records, and accumulated state when
qualifying an imported candidate.

Adam remains headless agent execution and history. System's MCP surface (`/mcp`) hides Adam's generic invocation tools and exposes named System tools instead; the Discovery agent runs in the team workspace sandbox (see `apps/studio/docs/agent-workflow-protocol.md`). Accepted work survives a disconnected client. Private invocations remain owned by their authenticated principal. Generic durable submission and MCP presentation improvements belong in Adam; organization identity, grants, shared objects, and review authority do not move there.

External-agent consent and credential records belong to Studio's existing identity and PostgreSQL authority. Every delegated operation must use current Casbin checks and the same owning commands, Yjs edits/checkpoints, and v2 acceptance path that its frontend uses. Do not create parallel shared-thread/document stores or a replacement login in Adam Runs or the old System dashboard.

The external MCP transport remains at the authenticated Adam boundary. Its protected-resource metadata names Studio's configured authorization server. Adam verifies the delegated credential through Studio's private adapter and invokes narrowly scoped owning operations with verified member/grant context; it never forwards browser cookies. Studio and all downstream product APIs remain private behind the established ingress composition. Changing the authorization authority does not authorize adding a second public ingress or bypassing the existing edge policy.

The historical System dashboard and `system-web` host are retired. Their tests do not qualify Studio or any installed client. Implement and validate against `apps/studio` and an isolated candidate before changing the running application.

[Foundry PR #8](https://github.com/gethamster/foundry/pull/8) merged connection settings, scoped grants and OAuth consent, the private owner-backed adapter, atomic document operations, and revision-bound review controls into the current application. Its repository checks and isolated PostgreSQL/browser qualification passed. Source publication does not update the running application; adoption is coordinated with the native System agent implementation.

[Adam PR #214](https://github.com/gethamster/adam/pull/214) merged the authenticated owner-backed MCP tools, recoverable durable submission, native client package adapter, correlated admission rejections, and receiving-session restoration for specialist lifecycle hooks. The SDK source is tagged [`v0.1.12`](https://github.com/gethamster/adam/tree/v0.1.12) at `b21578d389def6e353440380839c0d3acc1a7ef8`. All nine repository CI jobs passed, including the full workspace, PostgreSQL, lint/documentation, and six end-to-end shards; post-merge CI also passed. The [published CLI release](https://github.com/gethamster/adam/releases/tag/v0.1.12) passed checksums, archive-content and architecture checks for all four platforms. Its native macOS arm64 binary reports `0.1.12`, and a fresh generated consumer with an imported `memory/file` module compiled against the exact tagged SDK commit. This verification made no model calls.

The native System agent also completed an actual `codex/gpt-6.1-sol` Chief → Researcher → Chief journey against this SDK runtime. Persisted history recorded `subagent.called`, `subagent.completed`, tool-backed document reads, and the resumed root turn completing without a session failure. That canary used synthetic loopback identity with real model and Foundry services; it does not qualify production sign-in, background automation budgets, or the full artifact-to-release workflow. The native application retains its own package and execution identity under `apps/agent`; the upstream branch-agent example is a compatibility fixture.

[Adam PR #215](https://github.com/gethamster/adam/pull/215) subsequently published SDK/CLI [`v0.1.13`](https://github.com/gethamster/adam/releases/tag/v0.1.13) from `a642f5ee561619ab6c04a79c8e020bdaffb02eb6`. All nine source CI jobs and six release jobs passed. The owning team verified checksums, archive contents, platform architecture, and CLI execution for all four published archives. Native adoption uses this exact SDK revision. [Adam PR #216](https://github.com/gethamster/adam/pull/216) then merged the external-decision gateway definitions and plugin instructions at `96122f1a4c61c917578263c8e7ae8e257bcb521e` after all nine current-head CI jobs passed. The merged example and SDK files match the tested head; this example-only change leaves the published SDK unchanged. All nine post-merge CI jobs also passed. The official System plugin remains version `0.1.0`; its source revision and the SDK/CLI version are separate compatibility records.

## Required experience

### Connect once, keep the same organization identity

- Put **Connect your agent** in onboarding and the primary System conversation;
  provide connection management in settings. Offer Claude, OpenAI, Grok, and
  another compatible MCP client, with availability tied to qualification.
- Let the person select their instance, authenticate with its configured
  identity provider, and authorize organization/project access. A connection
  must resolve to the same member as their System browser session.
- Show the connected client, instance, granted access, connection health, and
  reconnect/revoke controls. Support multiple simultaneous connections without
  duplicating members, projects, or work.
- Use provider sign-in where officially supported. Connecting an agent does
  not assume its provider supplies a general-purpose System identity service.
  Keep internal execution credentials and model selection separate.
- Support starting installation from either System or the host's plugin flow.
  Verify an authenticated handshake before displaying a connected state.

### Complete the work in the primary agent

The installed plugin must teach the agent that it can delegate a desired
outcome to System and receive a built artifact. Its instructions and discoverable
tools must cover the full workflow:

1. Discover authorized projects, shared threads, documents, and outstanding
   decisions; choose existing context or start new work.
2. Agree the brief, submit work, refine requirements, answer delivery questions,
   and track progress without holding a conversation open.
3. Collaborate in shared threads and read, edit, and review versioned documents
   with named contributors and conflict handling.
4. Receive the built artifact, inspect changes, and access the preview for the
   exact revision being discussed.
5. Request changes or approve the exact revision as an authorized member;
   observe deployment and verification as distinct states.
6. Read findings and start scoped follow-up work while retaining its connection
   to the original thread and release.

Provide readable progress, documents, artifact views, preview access, and
approval controls inside supported host interfaces. Reuse shared MCP UI
capabilities before adding host-specific adapters. If a client cannot embed a
preview, return an authenticated preview link while keeping discussion and
decisions in the agent. Do not require a System-browser handoff for ordinary
collaboration or approval in a qualified client.

Instructions must preserve invocation and work identities, respect polling
guidance, handle human-input and authorization challenges, and distinguish a
rejected tool call from failed work. Discover pending work again after restart;
use host notifications only where verified. A closed host conversation must
not cancel accepted work or imply that a later notification is guaranteed.

## Interfaces, ownership, and invariants

| Owner | Required work |
| --- | --- |
| Adam upstream / Discovery integration | Own the authenticated external MCP transport, headless execution/history, and adapters to Foundry and the other owning APIs. Reuse durable invocations without creating shared product state. |
| Studio (`apps/studio`) | Own the current human frontend, Google identity, external-agent consent/grants, PostgreSQL objects, Casbin checks, Yjs document/checkpoint operations, command receipts, and v2 acceptance. |
| System | Own Studio and native agent source, installation/ingress composition, compatible component configuration, integration qualification, and coordination of plugin distribution. Connection UX is implemented in Studio. |
| Horde / Delivery and Sandboxes | Own durable Runs, build execution, revision-specific artifacts/previews, delivery questions, and progress evidence. |
| Releases | Own acceptance verification and promotion of the approved immutable commit and image digest. |
| Signals | Own findings and verification evidence exposed to the shared workflow. |
| Studio authorization server and configured identity provider | Studio binds external-client registration, consent, token issuance, and grant lifecycle to its existing member identity; the configured provider continues to authenticate the person. |

Expose project discovery, shared collaboration, artifact/preview retrieval,
review, release-status, and finding operations through versioned owning APIs
and equivalent MCP adapters. The Studio frontend and plugins must use those same
authoritative operations rather than separate copies of product state.
Keep product-specific plugin adapters with their owning implementation; System
records their compatible versions and installation requirements.

For external-agent principals, Adam's private-invocation ownership follows the
same member and organization/project across reconnections; it does not bind
ownership to a rotating client grant. Native gateways must additionally enforce
their owning live-grant and root-binding policy before returning invocation results or
accepting continuation/cancellation. Apply that check to all four lifecycle
tools, including idempotent start recovery, and any exposed session-history
route. Keep unresolved bindings denied while this path is qualified; shared
collaboration continues through Foundry's authorized project objects.

Adam `v0.1.12` supports recoverable `agent_start` submission. An authenticated
caller can retry unchanged arguments under the same principal with a persisted
`idempotencyKey`. Repeated submissions recover the original invocation,
including after a lost response;
changed arguments with the same key conflict. Keep the prohibition on blindly
retrying starts without a key. Foundry mutations use their owning `operationId`
receipts and revision checks. Carry these stable command/event identities
through HTTP, MCP, and frontend updates.

Return structured thread, Run, artifact/version, commit, preview, and release
references as they become available. Missing evidence remains pending or
unavailable; never invent a completed artifact, ready preview, or verified
release. Document writes must detect conflicts and preserve previous versions.

Authorize every operation against current member and project grants. Do not
weaken private invocation ownership to allow collaboration: shared objects
have their own authorization. Record the member and client that performed each
mutation. Revocation must prevent subsequent access through that grant.

Bind reviews to immutable content and release candidates. Stale approvals
cannot approve newer content, and connecting an agent does not authorize it to
approve everything autonomously. Respect explicit user decisions and configured
delegation policy. Required approvals and checks continue to gate automatic
promotion through Releases; add no GitHub-triggered promotion path.

### Human decisions requested from an external agent

The native candidate reserves review, acceptance, promotion, and release-policy
decisions for authenticated human handlers. A member's external-agent grant,
host tool approval, model prose, or local approval file cannot satisfy a required
human review. Preserve that boundary while adding a first-class decision request
and receipt flow; do not expose private native invocations to collaborators.

Implement proposed `decisions.request` and `decisions.get` operations through the
authenticated Adam adapter and Foundry's shared project authority. Foundry owns
a standalone challenge record because native intelligence decisions require an
existing private invocation; do not create a synthetic invocation for approval.
The external integration owner owns the new module and additive schema, with
coordinated adapters to the existing human command handlers and frontend.

Request creation must enforce the current grant's operation ceiling, project
scope, proposing member's permissions, and the assigned respondent's authority.
Use a persisted operation ID and canonical request hash; identical retries
recover one challenge, while changed requests conflict. Freeze the action,
target/version, policy revision, bounded expiry, and exact source evidence.
Scope submission identity to organization, project, member, and operation rather
than the rotating client grant. Reconnect may recover the original challenge or
receipt; it cannot replace the originating grant or extend the frozen expiry.
Keep document review, immutable acceptance, and release as separate actions;
requesting release cannot create missing document reviews or change policy.

Return a safe revision summary, opaque request ID, status, and a Foundry-generated
authenticated decision URL. The URL grants no authority and carries no bearer
token or caller-selected redirect. Only the assigned, currently authorized human
may approve or decline through the owning authenticated interface, with CSRF
protection. The external credential has no human-response endpoint.
Show the frozen document content or accepted commit, validation, preview, and
artifact digest before enabling approval. An opaque acceptance ID is insufficient.

At response and admission, recheck membership, the originating grant, respondent,
permissions, policy, expiry, thread version, and frozen document or preview
evidence. Serialize with the existing owning command path. Persist the human
decision and stable owning operation before dispatch; an uncertain outcome
reconciles that same operation. Return the canonical receipt through authorized
polling. Revocation blocks unadmitted work without erasing committed receipts.
Provide authenticated recovery of the original human response and owning operation
after an interrupted dispatch. Recover already committed acceptance or promotion
before considering a fresh action; report blocked automatic promotion separately
from an acceptance that already committed.
Reuse the existing review quorum, acceptance signing, and Releases promotion
checks rather than introducing a second approval implementation.

Qualify a host's authenticated embedded human controls before claiming decisions
complete inside it. A client that opens Foundry's authenticated decision surface
can request and observe the decision, but that browser fallback remains partial
host qualification against the requested primary-interface workflow. Ordinary
MCP approval prompts do not establish vendor-signed human-action evidence.

Before shipping, test creation replay/conflicts, unauthorized polling, forged
scope or human authority, wrong respondent, CSRF, revoked and expired grants,
stale source/policy/preview evidence, concurrent responses, lost receipts, and
duplicate acceptance/promotion. Prove the actual human controls and MCP receipt
readback against the same published owning implementation. The installed-client
artifact-to-release milestone remains open until these boundaries pass.

Foundry published the challenge flow and assigned-respondent browser surface through [PR #9](https://github.com/gethamster/foundry/pull/9), then published continuation and shared-summary privacy fixes through [PR #11](https://github.com/gethamster/foundry/pull/11) at `8191cb34bfaa42ad4bf308c8861384e6b4532a6a`. The earlier local runtime candidate matched PR #11's published source tree. The later projection repair is qualified separately below. Runtime adoption remains coordinated with the native application. Qualification executed 37 passing tests: 30 library tests, six PostgreSQL service tests, and one fresh-signing owning-acceptance test. This earlier isolated qualification count includes existing shared/native tests; the following coverage figures apply to that tested code scope, not the whole current PR #11 candidate. The measured affected production scope covered 92.56% of lines and 80.28% of LLVM functions; it does not describe whole-repository coverage. Recovery tests use real PostgreSQL, canonical review/acceptance records, and generated signing keys. Synthetic Releases responses test recovery semantics and do not establish a live promotion.

An actual Foundry browser approved frozen document content. Its completed receipt matched the command ledger, with one challenge, review, audit event, and command. An installed Codex app-server client using `gpt-5.6-sol` read that same canonical receipt through the authenticated SDK 0.1.12 fixture. A separately compiled gateway whose SDK crates and lockfile match published 0.1.13 then returned the receipt, recovered the exact original submission, and rejected a changed same-ID payload with HTTP 409. The ledger stayed unchanged. These local fixtures used synthetic loopback identity; they do not qualify production sign-in, embedded host approval controls, or the complete delivery workflow.

An installed Claude Code 2.1.263 client then used the official plugin from Adam `96122f1` and a gateway compiled against SDK `0.1.13` with the current published Foundry source. Its UI-created **Other MCP client** bearer connection resolved to the existing member and project. This run used synthetic local identity; the earlier native OAuth qualification is separate. Claude read projects, the shared thread, and its document; refined the document specification to sequence 1/version 2; and requested a fresh version-specific review. The assigned synthetic member completed that review in the authenticated Foundry browser, exercising the owning human-authority checks. Claude retrieved the canonical completed receipt, which matched the frozen request hash, payload, and human respondent.

Claude submitted feedback to the same Run and replayed the identical operation. Both returned the same canonical receipt, Run, and thread version without a duplicate. Actual progress reads completed. The resulting revision 3 candidate is ready with a fresh commit, validation evidence, the exact ready preview, scope, and frozen specification at sequence 1/version 2. Browser inspection and restart of the exact preview preserved its data, image, and source; Reset states and reload persistence passed. The assigned synthetic member then completed a fresh acceptance challenge through the authenticated Foundry browser. Installed Claude retrieved its canonical completed receipt with HTTP 200 and exit 0; the frozen actor, version check, commit, validation, preview, and artifact digest matched the reviewed candidate. The owning canonical release succeeded and promoted commit `3c7a9079d06f97a2ddab0553506d35ccec4198e5`. The deployed source, digest, and tree matched that release, health returned HTTP 200, and browser Reset/reload checks passed. These local results exercised the owning human-authority code with synthetic identity; they do not establish production sign-in.

The first strict installed-client thread read failed its consistency gate because it returned stale acceptance and preview references from the previous candidate alongside the successful release. Foundry subsequently published the projection repair through [PR #13](https://github.com/gethamster/foundry/pull/13), merged at `6787f77bb149e8feed7d3e71b75e78ff518e8a5d`; its PR and post-merge checks passed. Qualification used an isolated pre-release schema 25 candidate built from reviewed and tested source `9d7c888ce2164acc5215d67cfe0e0016520fe783`, rather than the full current main artifact, which also includes separate Signals/schema 26 changes. All four repair files byte-match the merged source; this does not establish full-tree artifact parity.

After the repair, installed Claude recovered the unchanged canonical acceptance receipt and read the thread with HTTP 200 and exit 0. The unchanged strict release check passed against the original frozen human proposal and the recovered owning reads: acceptance, actor, operation, source, validation, preview, artifact digest, successful release, and promoted commit remained coherent. The failed read and original evidence remain preserved. Releases owns verification of the signed acceptance and promotion; the client readback checks do not independently verify cryptography. The local installed Claude delivery-continuation workflow through a verified release is qualified with authenticated browser-link fallback for human decisions. This result does not establish production OIDC, embedded host approval controls, remote Claude connectors, or equivalent delivery in other hosts. The native workflow's earlier verified revision 2 remains separate owning evidence.

One earlier installed-client attempt received owning HTTP 200 results but spilled large tool output and reached its turn limit with exit 1. That failure remains part of the evidence. A subsequent private checker passed 31 offline checks covering strict same-event native MCP metadata, error handling, and provenance. Later installed-client reads using a shorter summary prompt completed with exit 0. Public shared summaries omit private execution bindings while the trusted control-plane, terminal, pending-work, lineage, and preview checks remain enforced. These checks do not establish embedded host approval controls or production OIDC sign-in.

Release qualification must preserve distinct principals. Releases records the acceptance signer in its canonical receipt; a separately authorized manual release has its own respondent and stable owning operation. Bind the acceptance, completed human release decision, and canonical promotion key independently. A local approval file, model narrative, or lifecycle label cannot substitute for these owning receipts. The native application retains ownership of its first Run, preview, revision, and release until an explicit verified handoff; external qualification must preserve that work.

Preserve the [identity and transport boundaries](identity-and-transport.md):
authenticated external access enters through Adam, while Horde, the bridge,
Releases, Signals, AX, ClickStack, and WALGIT remain private. Hosted clients need
a reachable authenticated endpoint; a fully private instance requires an
appropriately connected client. Self-hosting does not make external frontier
processing local: explain which selected context leaves the instance.

## Client qualification matrix

Qualify each named host independently. October 2 canaries used Claude Code 2.1.263 with the System skill/plugin and installed Codex app-server canaries with `gpt-5.6-sol`. The exact executable version for those earlier Codex canaries remains unverified; their helper recorded a fixed version label without independently capturing the runtime version. Both operated on the same Foundry project and document through authenticated MCP. These are local fixture results. Claude also completed the later published-source review and delivery-continuation canary described above; its later delivery-continuation workflow now passes through a verified local release after the projection repair. Embedded presentation and production sign-in remain unqualified.

Claude's registered public-client OAuth flow passed actual browser consent, S256 code exchange, installed-client reads, revocation, fresh consent/reconnection, and cancelled consent. The new connection retained the same member and project; the revoked connection became `needs-auth` without executing another owning operation, and cancellation created no grant. Browser identity came from Foundry's loopback smoke route for the existing fixture member, so this does not qualify Google or production OIDC sign-in. The client used an exact registered redirect URI and fixed callback port; no dynamic client registration or refresh-token support is implied.

Cross-client collaboration also passed. Bob's Codex client read Alice's Claude document at sequence 2/version 3, refined it to sequence 3/version 4, and recovered an identical duplicate without another revision. His build attempt returned HTTP 403 without changing the thread, Run, jobs, or artifacts. Alice then connected Codex through a separate UI-created bearer grant and retained her existing identity, access, and checkpoint history. Her edit advanced that same document to sequence 4/version 5; an identical retry preserved the revision. No user, membership, organization, or project was duplicated. That collaboration canary used the UI's **Other MCP client** mode; its results do not establish native OAuth support.

Claude subsequently read both teammates' changes and the checkpoint history through its reconnected OAuth grant. A saved stale edit returned HTTP 409 with an error result; the client reread the latest document without retrying an adjusted mutation. Independent before/after reads confirmed that sequence 4/version 5 and its content remained unchanged. These results qualify the collaboration and conflict boundaries, not artifact delivery, approval, release, or every host interface.

A separate native Codex app-server OAuth canary passed registered-client S256 consent and code exchange, followed by actual `gpt-5.6-sol` project and document reads through the issued credential. Revocation cleared the owning token; the cached client returned no tools and required authentication. Fresh consent created a new grant for the same member and project, while the old grant stayed revoked. Cancelled consent returned `access_denied` without another grant, and the successful reconnect cache continued to retrieve tools. Existing members, projects, prior connections, and the document at sequence 4/version 5 remained unchanged. This used the same loopback fixture identity boundary as Claude; Google sign-in, desktop/CLI UI, and delivery through a verified release remain unqualified.

A fresh OpenAI readback used the bundled `codex-cli 0.159.0-alpha.12.1` executable, whose version and binary hash were collected from the actual process. The client routed `gpt-5.6-sol` through the OpenAI provider and made one linked native System workflow `decisions.get` call. It received HTTP 200 and the completed human-acceptance receipt, exactly matching Claude's canonical receipt, including the signer, project, thread, source commit, promoted commit, and artifact digest. Switching clients preserved the existing grant, member, and project. This current executable qualifies that receipt read only; it does not inherit the earlier executable's collaboration or OAuth tests, or qualify the full OpenAI delivery workflow.

Native Codex setup requires an explicitly registered public client and its exact redirect URI, including the callback suffix derived by the installed client. Configure the fixed callback port and client ID; let Codex add the MCP resource automatically. An explicit `oauth_resource` override duplicated that field and was rejected by Foundry. The canary also retained unsuccessful local tool-approval and malformed-argument attempts; only the subsequent owning HTTP 200 reads count as success. Dynamic registration, refresh tokens, and automatic model fallback were not used.

| Client family | Documented foundation | System qualification |
| --- | --- | --- |
| Claude | [Remote connectors and authorization](https://support.claude.com/en/articles/11175166-get-started-with-custom-connectors-using-remote-mcp) | Claude Code 2.1.263: installed tools/plugin, registered-client OAuth consent/reconnect/revoke/cancel, shared-document edits, restricted member identity, idempotent replay, and conflict rejection/readback verified locally. A later bearer-mode run against published Foundry source verified browser-completed review receipt readback, feedback to the same Run, replay without duplication, progress reads, and a ready revision-specific artifact/preview. Fresh browser-completed synthetic-member acceptance, canonical receipt readback, and verified local release also passed. After the published projection repair, recovered canonical acceptance and coherent thread readback passed the unchanged strict release check. Local delivery continuation through verified release is qualified with authenticated browser-link fallback for human decisions; Claude remote connectors, production sign-in, and embedded UI remain unqualified. |
| OpenAI | [MCP-backed plugin UI](https://developers.openai.com/plugins/build/chatgpt-ui), [Codex app-server](https://developers.openai.com/codex/app-server) | Earlier installed Codex app-server canaries with `gpt-5.6-sol` (exact historical executable version unverified): bearer-based collaboration, edits/replay, denied build, and same-person switching verified locally. Separate native registered-client MCP OAuth consent, reads, revocation, reconnect, and Cancel denial also passed, as did MCP readback of an actual browser-completed review receipt. Current bundled `codex-cli 0.159.0-alpha.12.1` with OpenAI `gpt-5.6-sol` separately retrieved the exact completed acceptance receipt observed by Claude through one linked native System workflow call, preserving the existing identity and grant. This current version qualifies receipt readback only. An initial default-catalog WebSocket attempt returned a `gpt-6.1-sol` rejection after successful model-account authentication; that result describes the attempted route, not every route or account entitlement. The separate native application later qualified an HTTP-only `gpt-6.1-sol` route. No automatic model fallback was used. Desktop/CLI UI, ChatGPT, primary-agent/dot surfaces, embedded approvals, and full delivery remain independently unqualified. |
| Grok | [Custom MCP connectors](https://docs.x.ai/grok/connectors) | Planned; local qualification is paused pending user-performed authentication. Qualify the exact Grok/Grokbot host, presentation, and account requirements before advertising support. |
| Other MCP clients | Adam's authenticated Streamable HTTP contract | Planned; qualify a named reference client, including a local/open-weight configuration. |

For each tested host, record version/account requirements, installation package,
instance and component versions, test date, and evidence for connection,
delegation, collaboration, documents, previews, approval, progress recovery,
and revocation. Label each capability verified, unsupported, or unverified;
do not infer rich UI, notification, or login parity from tool discovery.

The installed Claude canary exposed a wire compatibility error: Adam advertised a newer MCP revision while returning older list shapes, so the client connected without loading tools. The corrected transport advertises implemented revisions through `2025-11-25`, negotiates a supported revision, and rejects unsupported subsequent headers and per-request envelopes before dispatch. Tests and the installed client verify the corrected tool path; newer protocol support must be implemented and qualified before being advertised.

## Milestones and acceptance

| Milestone | Completion evidence |
| --- | --- |
| 1. Connect and authorize | An invited member installs one client, grants scoped access, reconnects, and revokes it. Browser and agent map to the same member. Invalid/expired tokens, wrong audience, revoked grants, and cross-project access are denied. |
| 2. Deliver an artifact | Through the installed client, submit a brief, answer a question, refine the work, and receive a real artifact and revision-specific preview. Disconnect/restart and a lost submission response produce neither lost work nor a duplicate build. |
| 3. Collaborate across agents | Two members in different clients discuss the same thread and edit a shared document. Attribution and versions survive a conflict and one member switching clients. Private invocations and unrelated projects stay inaccessible. |
| 4. Approve and verify | An authorized member reviews and approves exact content from the agent. Stale approval and failed checks block promotion. Real deployment, smoke verification, failure, and recovery appear consistently in System and the client. |
| 5. Qualify and distribute | Every advertised client passes its own installed-plugin workflow. Publish setup instructions, supported capabilities, limitations, and compatible package/component versions. |

Implement regression tests before behavior changes. Include unit tests for
state/retry/review rules, integration tests for authorization and owning APIs,
and end-to-end tests in actual host clients; meet the repository's 80% coverage
requirement for changed code. Synthetic tool calls cannot replace installed
client acceptance. Capture failures and actual receipts without committing
credentials or private transcripts.

Release changed components through their owning repositories, then qualify the
compatible pinned artifacts in System. Passing these milestones does not
waive any [production-readiness gate](readiness.md). Update the companion
website's claims only from demonstrated capability evidence.
