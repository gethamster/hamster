# System MCP tools

Connected agents (Claude Code, Codex, others) reach System at `/mcp` on the
installation's public origin (for example `https://<tenant>.tryhamster.dev/mcp`)
with a member's grant. Studio answers it directly (MCP Streamable HTTP through the
`rmcp` SDK, protocol revisions 2024-11-05 through 2026-07-28, no server sessions) and
resolves the grant on every request. Every tool runs its Studio operation as that member
under current authorization; no caller supplies an actor, organization or credential.

A refused call returns `isError` with `structuredContent.error`:
`{code, status, message, retryable, recovery}`. `code` is `invalid_input`,
`unauthorized`, `forbidden`, `not_found`, `conflict`, `gone`, `unavailable` or
`internal`; `message` is Studio's wording (internal failures are never described);
`recovery` is the next step for that tool. For an unavailable change it names the
argument that makes a retry safe (`idempotencyKey` for `discovery_ask`, `operationId`
for the others); a read simply runs again.

Results that name a knowledge document (`knowledge_get`, `knowledge_search`,
`knowledge_list`) or a delivery thread (`threads_list`, `thread_status`) carry a
`studioUrl` on Studio's public origin. Some steps are a person's, such as accepting a
proposal; a client hands them that link. It grants nothing by itself.

## Discovery agent

The Discovery agent runs in the team's persistent workspace sandbox with the team
knowledge on disk. Studio only delivers the ask there; it never runs the agent itself.

| Tool | Use |
| --- | --- |
| `discovery_ask` | `{message, idempotencyKey, continueInvocationId?, outputSchema?}`: ask and wait for the turn: returns `invocationId` with `completed` (`result`), `failed` (`error`) or `input_required` (`inputRequests`) as soon as the turn settles, or `working` (with `pollAfterMs`) after about 50 seconds. Studio reads the agent's session as it runs, so the answer returns the moment the turn ends. A request with `_meta.progressToken` receives `notifications/progress` while it waits, naming the tool the agent is running. Reusing the key with the same message returns the same ask and, once finished, its answer, and redelivers an ask whose delivery was uncertain. `continueInvocationId` sends a follow-up into a finished ask's conversation so the agent keeps its context; the result keeps that `invocationId` and reports the follow-up's turn, and `discovery_status` reports the conversation's latest ask. A follow-up is refused while an earlier message there is unconfirmed. |
| `discovery_status` | `{invocationId}`: for an ask returned as `working`: `working` (poll after `pollAfterMs`; `progress` has `stepsCompleted`, `recentTools`, `lastActivityAt` and, after 10 minutes of silence or an unconfirmed delivery, `stalled: {reason, recovery}`), `input_required` (`inputRequests`), `completed` (`result`) or `failed` (`error`). Copies the session's latest events into Studio first. |
| `discovery_reply` | `{invocationId, responses:[{requestId, optionId? , text?}]}`: answer the agent's questions; the same ask continues. |

An ask does not stay `working` forever. It fails with `error.reason` and
`error.recovery` when its session ends before answering (`session_ended`), when
Studio could not deliver it or the agent never confirmed it within an hour
(`not_delivered`; retry with the same `idempotencyKey`), or after an hour with no
recorded activity (`stalled`). If a stalled ask later finishes, `discovery_status`
shows the answer.

Knowledge changes (drafting, publishing, proposing decisions) go through the
Discovery agent; acceptance is a human decision in Studio.

## Knowledge (read-only, published OKF Markdown)

| Tool | Use |
| --- | --- |
| `knowledge_search` | `{query, standing?, limit?, revision?}` lexical search |
| `knowledge_list` | `{types?, standing?, limit?, revision?}`, e.g. `types: ["decision"]`, `standing: "accepted"` |
| `knowledge_get` | `{id | path, revision?}` content, standing, rationale, links and backlinks. A decided record's `decided_revision` is the proposal revision the person reviewed; recording the decision published a newer one. |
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
| `threads_list` | `{}`; threads are started by asking the Discovery agent |
| `thread_status` | `{threadId}` state, progress, bound baseline, coding attempts, open questions |
| `thread_steer` | `{threadId, operationId, message}` guidance to the thread's delivery agent |
| `thread_answer` | `{threadId, questionId, operationId, answer}` answer the agent's question |
| `thread_retry` | `{threadId, deliveryId, operationId}` retry an exhausted or authority-blocked delivery (the owner grant must be active) |

`operationId`: 1–128 ASCII letters, digits, `.`, `:`, `_`, `-`. Persist it with
the request; after an uncertain result retry with the same ID and arguments.
Reusing an ID with different arguments is a conflict.

## MCP Events

Instead of polling, a client can be told when something changes. System implements
OpenAI's [MCP Events](https://developers.openai.com/plugins/build/mcp-events) webhook
profile (protocol `2026-07-28`): `initialize` and `server/discover` advertise
`capabilities.events`, and `events/list`, `events/subscribe` and `events/unsubscribe`
are served at `/mcp` with the same grant as the tools.

| Event | Argument | `change` |
| --- | --- | --- |
| `discovery.updated` | `invocationId?` | `completed`, `input_required`, `failed`. The payload is the `discovery_status` result plus `change`. |
| `thread.updated` | `threadId?` | `started`, `ready`, `question`, `blocked`, `completed`, `failed`, with `state`, `progress`, open `questions`, `results` and undelivered `deliveries`. |

- A subscription belongs to the subscribing grant and only reports what that grant can
  read through `discovery_status` or `thread_status`; the read runs again, under the
  grant's current authorization, before every event. Revoking the connection ends its
  subscriptions.
- **Subscribe** takes `delivery: {mode: "webhook", url, secret}`. The `whsec_` secret
  decodes to 24–64 bytes, and a signed `{"type":"verification","challenge"}` request must
  be answered with the same `challenge` before the subscription is active. IDs are
  deterministic over grant, URL, event and canonical arguments, so subscribing again
  refreshes. The default lifetime is 24 hours; `ttlMs: null` means no expiry. A grant
  holds at most 50 subscriptions.
- **Delivery** follows Standard Webhooks (`webhook-id`, `webhook-timestamp`,
  `webhook-signature`) plus `X-MCP-Subscription-Id`: one event of at most 256 KiB per
  request, up to three retries with the same `eventId`. `410` drops the subscription,
  `413` drops the event. Events are not replayable (`cursor: null`).
- **Callbacks** must be HTTPS and every resolved address public; the vetted address is
  pinned for the connection and redirects are refused.
- Agent-written text (`result`, `inputRequests`, `error`, `progress`, `questions`) is
  untrusted content, named in the payload's `untrusted` list and truncated to 4000
  characters.
- Studio sweeps stored state every 5 seconds, so an event arrives up to one sweep after
  the change is stored.
