# External agents

Foundry owns the human identity, project grants, shared work, documents, and delivery decisions. Adam owns the authenticated external MCP transport and durable headless invocations. The System repository composes those services; its earlier dashboard is not the current workspace.

The native `system-agent` application supplies Chief, specialists, skills, memory,
and continuing coordination. Browser conversations already use Adam sessions,
history and streaming; connectivity alone does not supply those intelligence
capabilities. New qualified conversations select their configured application and
runtime. Existing conversations retain their execution owner and history.
An organization Chief conversation can begin before a repository is connected;
delivery requires an explicitly authorized project with a backend binding.

## Connection boundary

The current workspace exposes **Connect your agent** in its main conversation and **Agents** in personal settings. Users keep their existing Foundry account and project permissions across connections. Each connection grants one project; its token cannot select another actor, organization, or project. Multiple connections do not create people or workspaces.

Foundry issues hashed, expiring access tokens after its existing session and CSRF checks. Configured OAuth clients use authorization-code flow with S256 PKCE, exact registered redirect URLs, explicit project consent, and an MCP resource binding. The existing Google login remains the identity authority. Claude, OpenAI, and Grok are client choices, not alternate identity providers. Internal model credentials remain separate.

Adam validates each external credential through the private Foundry adapter. Every workflow operation rechecks the grant and live resource policy in Foundry; private thread and document permissions still apply. Browser cookies are never forwarded to Adam. Reconnecting replaces the grant, and revoking removes further agent access. Work already accepted by an owning delivery service remains subject to that service’s lifecycle and permissions.

An active external turn retains its admitted actor and grant. Adam rejects steering from a different actor or project without stopping the admitted turn, and records `delivery.rejected` in the existing session stream with the stable delivery IDs, current turn ID, and `actor_scope_conflict` reason. Foundry correlates that receipt to the sender and asks them to wait for the active turn before sending again. Rejected text never reaches the model or its tools.

## Configuration

Configure these values privately; never put access tokens or service secrets in a repository or browser bundle. Existing installations with agent settings absent keep the integration disabled.

| Setting | Purpose |
| --- | --- |
| `FOUNDRY_AGENT_MCP_URL` | Exact public Adam MCP resource URL, normally ending `/eve/v1/mcp`. |
| `FOUNDRY_AGENT_OAUTH_CLIENTS_JSON` | Array of registered clients: `client_id`, `name`, `provider` (`claude`, `openai`, `grok`, `other`), and exact `redirect_uris`. |
| `FOUNDRY_ADAM_SERVICE_SECRET` | Private service authentication shared with Adam. |
| `ADAM_FOUNDRY_SERVICE_SECRET` | Same private service secret. |
| `ADAM_FOUNDRY_TOOLS_URL` | Private Foundry origin accessible only by trusted services. |
| `ADAM_FOUNDRY_PUBLIC_ORIGIN` | Foundry authorization-server issuer used by MCP discovery. |
| `ADAM_EXTERNAL_MCP_RESOURCE` | Same canonical resource as `FOUNDRY_AGENT_MCP_URL`. |

The authorization server publishes `/.well-known/oauth-authorization-server`, `/oauth/authorize`, and `/oauth/token`. This implementation requires registered clients; it does not offer dynamic registration or refresh tokens. A compatible client may instead use a manually issued access token. Settings display native OAuth as unconfigured when that provider has no registered client.

Public installation routing must preserve the authenticated Adam ingress and keep downstream services private. Publishing Foundry OAuth authorization endpoints through the approved ingress requires explicit installation composition; adding these routes does not by itself expose another public service. Production composition and the System readiness gates remain required.

## Shared workflow

Adam’s `system_workflow` tool calls Foundry’s owning operations directly. It can discover its authorized project, read shared threads and documents, create/refine work, apply conflict-checked document edits, inspect checkpoints, and invoke existing review/build/feedback/accept/release/finding commands. These commands retain Foundry’s existing durable receipts, expected versions, exact acceptance proofs, and backend service checks. The four durable `agent_start`, `agent_get`, `agent_update`, and `agent_cancel` tools remain available for headless delegation.

The branch-agent example qualifies the adapter locally while the native System agent owns the application runtime. Its model tool set disables ambient shell, filesystem, web, and subagent tools. Connector discovery also rejects; document operations and delegated workflow calls use the existing Foundry authorization boundary. Publish reusable Adam transport/protocol changes and Foundry integration changes through their owning repositories, then coordinate native-agent adoption before changing an installed runtime.

Mutation callers retain the same operation ID after a timeout or lost response. A changed request needs a new operation ID. Document editing requires the observed sequence and an unambiguous text match; stale changes return a conflict rather than replacing concurrent work. An artifact, preview, or release exists only when the owning service returns its real reference and evidence. An unconnected project can collaborate but cannot claim a completed build.

## Qualification

Client support is qualified separately. An MCP resource view is an optional presentation surface; conversational tool results remain the common path. An authenticated preview link is the fallback when a host cannot embed it.

| Client | Target path | Evidence required before advertising support |
| --- | --- | --- |
| Claude | Remote MCP; native resource view where supported | Installed-client OAuth and complete delivery canary. |
| OpenAI | MCP-backed plugin with optional native resource view | Registered client OAuth, plugin install, and complete delivery canary. |
| Grok web | Custom remote MCP | Actual web-client authorization and complete delivery canary. |
| Grok Bot | Installed plugin/client | Separate installed-product test; Grok web support is not evidence. |
| Other MCP clients | OAuth or manually issued token | Exact client/version and completed conversational workflow. |

Local service and browser tests use a fresh PostgreSQL database and the existing explicitly isolated smoke identity mode. They prove grant/policy behavior and UI wiring, not Google sign-in, native client parity, or verified production delivery. Qualification must additionally cover two members using different clients on one shared thread/document, switching clients, reconnect/revoke, denied access, duplicate submissions, stale documents and approvals, failed builds, interrupted host conversations, and real artifact/release evidence.

On October 2, 2026, installed Claude Code 2.1.263 loaded all five MCP tools and used manually issued credentials for two separate fixture members on one shared document. Alice read the project, thread and document, then edited sequence 0/version 1 to sequence 1/version 2. An identical retry with the same operation ID and original expected sequence returned that saved revision. Bob read Alice's change, edited sequence 1 to sequence 2/version 3, and read back the shared result using the packaged skill and reference. Bob's owner projection retained his restricted permissions. These canaries prove two identities using the same installed client; they do not prove registered-client OAuth, cross-client support, a native embedded view, or a completed build/release.

Codex CLI 0.153.4 rejected the requested `gpt-6.1-sol` model with HTTP 400 before its tool canary could run. That client/model combination remains unqualified, and the test did not fall back to another model. MCP wire qualification uses the implemented `2025-11-25` response contract; clients requesting newer revisions must negotiate a supported revision.
