# External agents and native System execution

A person can connect a compatible external agent to their organization's System
instance. Studio owns identity, shared work, authorization, and human decisions;
changing clients does not transfer those responsibilities to the agent provider.
Client interoperability and complete delivery qualification are separate claims.

## Outcome and product direction

The native System application uses the pinned Adam SDK for Discovery and Delivery.
System's lifecycle owner runs those roles in OpenShell environments. External
clients use named System operations to read authorized context, propose work,
follow progress, and retrieve durable receipts. They do not acquire unrestricted
shell access, another participant's private sources, or human approval authority.

## Current implementation and ownership baseline

| Owner | Responsibility |
| --- | --- |
| Studio (`apps/studio`) | Identity bindings, membership, PostgreSQL workspace state, resource authorization, knowledge, command receipts, and human decisions |
| Native System application (`apps/agent`) | Discovery and Delivery definitions, scoped tools, and model-facing behavior |
| Adam SDK | Durable sessions, model execution, streaming, and native application mechanisms |
| System lifecycle owner and OpenShell | Generation-bound environment lifecycle and isolated execution |
| Releases | Verification and promotion of the exact accepted source and artifact |
| Signals | Operational observations and findings |

The single `system-agent` executable selects the role from its prepared workspace
or thread binding. Separate `chief` and `minion` compiler outputs remain part of
the bundle; they are not separate runtime binaries. See the
[agent guide](../apps/agent/README.md) and
[thread lifecycle](../apps/studio/server/examples/THREAD_MINION.md).

Chief delegates new delivery through `create_thread` (`team.delegate`).
The native catalog omits the former Run start, inspect, and question-answer shims;
the generic workspace action schema has no Build action. Studio rejects fresh
legacy Build requests before reserving a command. The browser no longer offers
the old Build setup or a fresh Prototype entrypoint.

The [retained delivery module](../delivery/README.md) supports historical reads
and exact recorded-request reconciliation. Existing requests retain their original
endpoint and identity; this does not permit a new legacy Run or require a new
Horde release. Historical previews and accepted release evidence remain readable.

## Interfaces, ownership, and invariants

The authenticated MCP boundary exposes named System tools. Studio remains the
authorization authority, verifies delegated member/grant context, and owns the
shared objects. The native agent calls Studio's private operation adapter;
models cannot supply their own organization, actor, or session identity.
See [native contracts](../apps/agent/docs/contracts.md) and
[agent authorization](authorization.md).

Keep the original `operationId` across a lost response. Retrieve the owning
receipt before interpreting completion or retrying. A tool call, model statement,
or completed runtime session is not evidence of a committed release. Changes to
client/provider selection must preserve the existing grant and workspace scope.

### Project repositories

Chief looks up the repositories currently connected to the project before
reading source. Delivery starts at project scope and can list available
repositories and check out individual repositories into sibling directories.
A replacement environment restores checkpointed work for repositories the
Thread still has permission to access.

Thread reads report repository-specific submissions and pull requests in
`sourceChanges`. A Thread with one change still reports its singular source
fields. Each Our Git submission or GitHub pull request keeps its own repository,
base branch, and reviewed commit.

### Human decisions requested from an external agent

An external client may request a human decision for a frozen proposal. Studio
owns the authenticated respondent, current permissions, exact source versions,
preview, and artifact identity. The agent cannot approve on a person's behalf.
A person may accept a proposal on its MCP Apps card where the host offers Accept;
that is their own decision, recorded with channel `mcp-app`.
Use the authenticated browser decision when the client lacks a qualified embedded
control; return the canonical decision receipt to the original requesting client.

Review, acceptance, and release remain distinct operations. A release must match
the accepted checkpoint and artifact. A timeout after a committed decision must
recover that same receipt instead of requesting another approval. Readback must
retain the original proof and successful release identity; see the
[acceptance rollout preflight](install.md#naming-upgrade).

## Client qualification matrix

Qualify each named client/version and transport against the actual installation.
OAuth consent, reconnect/revocation, scoped reads, durable writes, human decisions,
and a complete delivery journey need their own evidence. Success in one client
or a previous candidate does not qualify another executable or current provider.

## Milestones and acceptance

Verify identity and scope first, then real context/tool use, stable retry identity,
human decision receipt recovery, and exact release readback. Record the source,
artifact, client, environment, passed checks, and outstanding limitations. Keep
credentials, raw transcripts, and private receipts outside the source repository.

## Collaboration evaluation contracts

The [collaboration scenarios](../apps/studio/docs/collaboration-eval-contracts.md)
define the proposed acceptance contract for building features across members’ own
clients: shared context, decisions, outstanding questions, teammate outreach,
notifications, and delivery against accepted knowledge. They distinguish current
implementation from target gaps and require evidence per client and transport.
