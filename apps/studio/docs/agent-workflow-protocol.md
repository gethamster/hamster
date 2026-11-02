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
| `discovery_ask` | `{message, idempotencyKey, outputSchema?}`: ask and wait for the turn: returns `invocationId` with `completed` (`result`), `failed` (`error`) or `input_required` (`inputRequests`) as soon as the turn settles, or `working` (with `pollAfterMs`) after about 50 seconds. A request with `_meta.progressToken` receives `notifications/progress` while it waits. Reusing the key with the same message returns the same ask and, once finished, its answer. |
| `discovery_status` | `{invocationId}`: for an ask returned as `working`: `working` (poll after `pollAfterMs`), `input_required` (`inputRequests`), `completed` (`result`) or `failed` (`error`). Reads stored state. |
| `discovery_reply` | `{invocationId, responses:[{requestId, optionId? , text?}]}`: answer the agent's questions; the same ask continues. |

Knowledge changes (drafting, publishing, proposing decisions) go through the
Discovery agent; acceptance is a human decision in Studio.

## Knowledge (read-only, published OKF Markdown)

| Tool | Use |
| --- | --- |
| `knowledge_search` | `{query, standing?, limit?, revision?}` lexical search |
| `knowledge_list` | `{types?, standing?, limit?, revision?}`, e.g. `types: ["decision"]`, `standing: "accepted"` |
| `knowledge_get` | `{id | path, revision?}` content, standing, rationale, links and backlinks |
| `knowledge_links` | `{id, depth?, rels?, direction?, limit?, revision?}` typed link traversal; `complete` is false when the depth bound or result limit cut the walk short |
| `knowledge_context` | `{request, seeds?, revision?}` required decisions and methods with reasons, selection completeness, proposals, documents, questions and related work |

`knowledge_context` separates required guidance from ranked supporting context.
Required guidance is structural: accepted records reached from the seeded or
matched feature/scope documents through `constrained_by` or `depends_on` (or a
record that `constrains` them), accepted records whose `applies_to` key matches
the seeds or is named by the request, and accepted methods that are unscoped or
scoped to the work. A superseded link target resolves to its single accepted
replacement. `references` and every other relation are supporting context, never
policy. Required records are never truncated; excerpts shorten instead. When
`selection.complete` is false, `selection.unresolved` lists each gap
(`missing_or_unreadable`, `no_effective_guidance`, `multiple_replacements`,
`traversal_incomplete`, `required_overflow`) and `team_delegate` refuses the scope
until it is resolved.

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
