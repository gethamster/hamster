# System MCP tools

Connected agents (Claude Code, Codex, others) reach System at `/mcp` on the
installation's public origin (for example `https://<tenant>.tryhamster.dev/mcp`)
with a member's grant. Studio answers it directly (MCP Streamable HTTP through the
`rmcp` SDK, protocol revisions 2024-11-05 through 2026-07-28, no server sessions) and
resolves the grant on every request. Every tool runs its Studio operation as that member
under current authorization; no caller supplies an actor, organization or credential. A refused
call returns `isError` with `structuredContent.error`.

## Discovery agent

The Discovery agent runs in the team's persistent workspace sandbox with the team
knowledge on disk. Studio only delivers the ask there; it never runs the agent itself.

| Tool | Use |
| --- | --- |
| `discovery_ask` | `{message, idempotencyKey, outputSchema?}`: start an ask; returns `invocationId` and `status` immediately. Reusing the key with the same message returns the same ask. |
| `discovery_status` | `{invocationId}`: `working` (poll after `pollAfterMs`), `input_required` (`inputRequests`), `completed` (`result`) or `failed` (`error`). Reads stored state. |
| `discovery_reply` | `{invocationId, responses:[{requestId, optionId? , text?}]}`: answer the agent's questions; the same ask continues. |

Knowledge changes (drafting, publishing, proposing decisions) go through the
Discovery agent; acceptance is a human decision in Studio.

## Knowledge (read-only, published OKF Markdown)

| Tool | Use |
| --- | --- |
| `knowledge_search` | `{query, standing?, limit?, revision?}` lexical search |
| `knowledge_list` | `{types?, standing?, limit?, revision?}`, e.g. `types: ["decision"]`, `standing: "accepted"` |
| `knowledge_get` | `{id | path, revision?}` content, standing, rationale, links and backlinks |
| `knowledge_links` | `{id, depth?, rels?, direction?, limit?, revision?}` typed link traversal |
| `knowledge_context` | `{request, revision?}` applicable decisions, method, proposals, documents, questions and related work |

Standing is `accepted` (current guidance), `proposed`, `historical` (rejected or
superseded) or `reference`. Every result names its exact revision.

## Delivery threads

| Tool | Use |
| --- | --- |
| `threads_list` | `{}` |
| `thread_status` | `{threadId}` state, progress, bound baseline, coding attempts, open questions |
| `thread_steer` | `{threadId, operationId, message}` guidance to the thread's delivery agent |
| `thread_answer` | `{threadId, questionId, operationId, answer}` answer the agent's question |
| `thread_retry` | `{threadId, deliveryId, operationId}` retry an exhausted delivery |

`operationId`: 1–128 ASCII letters, digits, `.`, `:`, `_`, `-`. Persist it with
the request; after an uncertain result retry with the same ID and arguments.
Reusing an ID with different arguments is a conflict.
