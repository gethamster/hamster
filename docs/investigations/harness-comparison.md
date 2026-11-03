# Harness comparison: Studio ↔ Adam vs `~/dev/studio`

Investigation only; nothing here changes code or services.

| Source | Revision examined |
| --- | --- |
| oss-system (this repo) | `4e9716d9` (branch `maxtuzz/harness-comparison`, = `main` at start) |
| PR #457 (`maxtuzz/mcp-client-guidance`) | fetched head, read for context |
| Adam (`gethamster/adam`) | `0ea9cbb` (`~/.cargo/git/checkouts/adam-c9f7bafe1e81d11a/0ea9cbb`, the rev `apps/agent` pins) |
| `~/dev/studio` | `f2dd19c565` (branch `dev`) |

Legend: **[V]** verified by reading the code at those revisions; **[I]** inferred (code shape, docs,
or reasoning) and not exercised. No local runtime test was run; see §6 for why and for the
experiments that would settle the open points.

## TL;DR

- **Max is right about the shape, wrong about the premise.** `~/dev/studio` does *not* return
  verbatim streamed responses and does not use the AI SDK UI/stream layer at all; its MCP
  `ask_hamster` also holds the call (20 s) and then returns `pending` for polling, exactly like
  `discovery_ask`. What it does differently is structural: **the process that runs the model
  writes the history and the turn's state itself, once.** Nothing re-derives "is it done?" from a
  copied event log.
- **oss-system's problems come from Studio inferring turn state by re-reading a copy of a log
  that a remote harness owns.** Adam already provides what a harness should: an append-only
  per-session event log with stable indices, turn boundaries tagged with the message's delivery
  ID, idempotent delivery IDs, durable turns that survive a process restart, and a bounded
  catch-up read. Studio uses almost none of that directly. It copies the log on every read
  (`Freshness::Required`), re-reads the *whole* stored transcript every second per held ask,
  every 5 s per MCP Events subscription, and every 3 s per open chat tab, then reduces it to a
  status with heuristics. PR #457 adds more heuristics (stalled after 10 min, lost after 60 min).
- **The brief's hang hypothesis is mostly refuted.** With `includeTailIndex=1`, Adam bounds the
  response at the tail it observed and closes it immediately when nothing is new
  (`serialize_as_ndjson`: `if event_limit == Some(0) { return; }`). The transcript copy does not
  sit on the 60 s lease. The more likely hang sources are below (§2.9), chiefly the 600 s
  progress-token wait and an unbounded final re-read past the 50 s deadline.
- **Recommendation:** borrow `~/dev/studio`'s *explicit turn record written by whoever knows*, and
  Adam's own client technique (*send → follow the session stream from the pre-send cursor → stop
  at this delivery's turn boundary*). One cluster-safe follower per active session appends events
  and maintains a `conversation_turns` row per delivery. Asks, status, Events and the chat UI read
  or wait on that row (Postgres `LISTEN/NOTIFY`), never the harness. This deletes the per-read
  sync, the 1 s/3 s/5 s re-read loops, the transcript reducers, and most of PR #457's liveness
  guesses. Keep Studio-owned transcripts (ADR 0008); they are required by sandbox generations.

---

## 1. How `~/dev/studio`'s harness works

The conversational agent is a NestJS service (`apps/ai`). The HTTP send enqueues a BullMQ job. A
worker runs an AI SDK `ToolLoopAgent` (`ai@7.0.148`) and writes everything to Supabase Postgres.
Delivery uses separate runtimes (Horde v2 on E2B, and hosted coding agents including Claude
Managed Agents).

| Concern | `~/dev/studio` behavior | Where |
| --- | --- | --- |
| **Send / reply** | Request/response *enqueue*, not a stream. `POST /chat/:threadId/messages` inserts the user `thread_items` row and adds a `process-chat-message` job (`attempts: 5`, exponential backoff), returning the item plus `aiTurnExpected`/`queuePosition`. The reply arrives over Supabase Realtime: durable `thread_items` rows (`streaming_message`, `streaming → completed`) as `postgres_changes`, plus best-effort Broadcast *cumulative* text snapshots. **Output is re-derived, not passed through:** `createStreamConsumption` routes `text-delta`/`reasoning-delta`/`tool-*` parts into separate rows; tool results are capped. No `UIMessage` stream, `toUIMessageStreamResponse`, `resumable-stream` or `useChat` anywhere [V]. | `apps/ai/src/modules/chat/chat.controller.ts` `sendMessage`; `chat.service.ts` `processUserMessage`; `shared/repositories/chat.repository.ts` `broadcastStreamingSnapshot`, `createStreamingMessage`…`completeStreamingMessage`; `common/aisdk/sdk.ts` `createStreamConsumption` |
| **History ownership** | Postgres is the source of truth, written **by the worker that runs the model** (as the team AI user). Turn identity = the triggering user `item_id`. Per-step `ModelMessage[]` checkpoints are upserted into `ai_turn_checkpoints` from the agent's `onStepEnd`, best-effort. History for the next turn is rebuilt from rows (windowed, with a capped turn-context summary) [V]. | `sdk.ts` `agentGenerateWithStreaming` → `checkpointPersistence.saveStep`; `chat.repository.ts` `saveTurnCheckpoint`; `modules/memory/memory.service.ts` `getTurnMessages` |
| **Restart / lost connection** | Lost client: nothing to resume on the wire; re-read rows and re-subscribe; snapshots are full-text so they self-heal. Worker death: BullMQ stalled-job redelivery (`lockDuration` 900 s, `maxStalledCount` 2). On redelivery the consumer releases the stale thread lock, stale-marks the crashed tail, and seeds the agent from the last checkpoint. SIGTERM parks the job (`DelayedError`) for another worker [V]. | `bullmq/consumers/chat-processing.consumer.ts` `runJob`; `ai-agent.service.ts` `executeAgentOrchestration`; `bullmq/consumers/turn-handoff.ts` |
| **Long turns / tools / progress** | `stopWhen: [isStepCount(maxTurns‖10), …stopOnValidToolCall('ask_questions')…]`, plus an outer round loop (max 5). Stream-part idle timeout 120 s, turn watchdog 300/600 s ceiling, stall retry ×2 from checkpoint. Progress is *rows*: one action row per tool call, reasoning rows, status text [V]. | `orchestration/agent.ts`; `common/aisdk/stream-idle-timeout.ts` |
| **Input requests** | The turn **ends**; it does not pause. `ask_questions` writes `threads.pending_questions` and stops the loop. The answer is a new user message (`question_set_answers`), checked against the open question set in one transaction, and starts a new turn [V]. | `tools/questions/ask-questions.tool.ts`; `chat.service.ts` `createQuestionAnswerThreadMessage` |
| **Cancellation** | `POST /chat/:threadId/abort-streaming`: drop queued items; set a Redis abort flag only if this item holds the thread lock (Lua) and publish; the worker flips an `AbortController` passed as `abortSignal` into `agent.stream`. Committed tool effects are not compensated [V/I]. | `chat.service.ts` `abortStreaming`; `thread-queue.service.ts` `signalAbort` |
| **Idempotent retries** | **Chat send is not idempotent**: `client_message_id` only reconciles optimistic UI. The Go MCP client warns "Do not repeat ask_hamster automatically because that can create a duplicate turn". Execution is at-least-once; mutating tools get a ledger (`ai_tool_idempotency`). Delivery sends do dedupe [V]. | `packages/go/ops/chat.go:351`; `orchestration/tool-resolution.ts` `wrapMutatingToolsWithIdempotency` |
| **Concurrency per session** | One run per thread: Redis `SET NX` lock `thread:processing:{id}` (300 s TTL, renewed) plus a per-thread FIFO. Mid-turn messages queue; in rooms and work threads a newer human message supersedes the running turn (turn epochs) [V]. | `modules/chat/thread-queue.service.ts` |
| **External callers** | All poll. MCP `ask_hamster` posts and then polls rows every 500 ms for **20 s** (1.5 s settle window), then returns `pending` + `turn_id` for `get_hamster_reply`. CLI, Slack and voice poll the same way [V]. | `packages/go/ops/chat.go` (`askHamsterWaitBudget = 20 * time.Second`, `chatPollInterval`) |
| **Remote runtimes** | Claude Managed Agents: Anthropic owns the real history. A BullMQ consumer subscribes to the SSE event stream, then replays `events.list` after a stored `last_event_id` cursor, deduping by event ID. It also has idle deadlines, status polls, a reconcile cron, and re-enqueues in-flight streams on boot. Horde v2: Postgres-leased delivery session, ACP events persisted to `horde_delivery_session_events` and replayed into a recovered sandbox [V, partly]. | `coding-agent/providers/anthropic-agents.provider.ts`; `coding-agent/jobs/anthropic-stream.consumer.ts`; `coding-agent-stream-session.ts` `checkpoint` |

Weaknesses worth not copying:

- non-idempotent chat send;
- best-effort checkpoints;
- two lock systems (the Redis thread lock and the BullMQ job lock) that must agree;
- human-in-the-loop as a new turn with windowed memory;
- a Managed Agents feed that cannot resume, so each attempt re-lists the whole history.

The pattern from the Managed Agents path is directly relevant: *one consumer per remote session,
subscribe then catch up from a durable cursor, dedupe by event ID, write a projection.* That is
what Studio should do with Adam.

## 2. How oss-system works today

### 2.1 What the harness (Adam) offers [V unless marked]

- **Send:** `POST /eve/v1/session/{id}` returns **202 at once** (`session_message_route` →
  `SessionRuntime::dispatch`, `accepted_response`). There is no send-and-wait route and no streamed
  POST. Body: exactly one of `message` or `inputResponses`, plus optional `deliveryId`, `turnPolicy`,
  `outputSchema`, `clientContext` (`request.rs::parse_session_message_body`). A not-yet-started
  session returns 409 `session_not_ready` (safe to resend).
- **Idempotency:** a `deliveryId` is namespaced per principal (`eve:browser:…`) and **deduplicated
  inside the run** by an unbounded `seen_delivery_ids` set that is rebuilt on replay
  (`input_queue.rs:113,151`). A duplicate POST gets the same 202. Creation is idempotent by
  `operationId`.
- **Event log:** an append-only stream in the run's SQLite journal (`<app_root>/.adam/adam.db`,
  table `stream_chunks(run_id,name,idx…)`). One chunk is one event, so indices are stable. Events
  carry `meta.id` and `meta.deliveryIds`. Turn boundaries are `session.waiting` / `session.completed` /
  `session.failed` (`is_current_turn_boundary_event`). There are 35 event types, including
  `input.requested`, `turn.failed` and `turn.cancelled`.
- **Stream read** (`create_session_stream_response`, `serialize_as_ndjson`):
  - `startIndex` is absolute (or negative from the tail).
  - `includeTailIndex=1` sets `x-eve-stream-tail-index` **and bounds the body to `tail-start+1`
    events**; it returns at once when that is 0.
  - `streamControlVersion=1` adds a 10 s heartbeat and a hard 60 s lease ending in
    `{"$eve":"stream.lease-ended"}`.
  - Without the tail flag, the read follows live across turns until the lease ends, the client
    leaves or the session closes.
- **Durability:** a session is a durable workflow run with a 30 s ownership lease. After a process
  crash, another claim replays the journal, and committed step results are memoized. **An
  in-flight turn resumes; no terminal event is written for the crash.** A sandbox that is
  *replaced* loses the SQLite file and therefore the session.
- **Concurrency:** one run owner, and input is serialized through the run's inbox. The default
  `turnPolicy` is **`Steer`** (`adam-protocol/src/session.rs:343`): a message mid-turn interrupts
  generation and folds into the same turn. `Queue` waits for the boundary.
- **Cancel:** `POST …/cancel {turnId?}` applies only to the matching turn and emits `turn.cancelled`.
- **Input requests:** `input.requested` parks the turn. They are answered with
  `POST …/{id} {"inputResponses":[…]}`; the same turn continues.
- **Adam's own client** (`adam-client/src/message_response.rs`, `open_stream.rs`): send, then
  follow the stream from the pre-send cursor, keep only events whose `meta.deliveryIds` contain
  this delivery, and stop at the turn boundary. It reconnects on lease end from the cursor.
  **This is the intended way to "get the reply".**

### 2.2 Send [V]

`conversations.rs` `send_scoped` → `operations::begin` (a `backend_operations` row:
pending → dispatching with an 80 s lease) → `send_upstream_once`:

- takes a per-conversation advisory lock in a transaction held across the HTTP call;
- refuses if any other `agent_message` is `unknown`/`dispatching` ("Reconcile the previous agent
  message…");
- pre-creates the session with `studio-prewarm:{conv}[:{gen}]`;
- posts the message with `deliveryId = "{actor}:{operation}"`, retrying `session_not_ready` for
  20 s (`deliver_within`);
- records the session binding and `touch`es `last_activity_at`.

`operations::finish` then marks the row `complete`, `unknown` (on `Unavailable`) or `rejected`.
The receipt, including Adam's echoed `deliveryId`, is stored in the operation's result. Studio sends
no `turnPolicy`, and the agent's Eve channel sets none (`apps/agent/agent/channels/eve.rs`), so
**Chief chat messages sent mid-turn steer the running turn** [V by composition].

### 2.3 History and its ownership [V]

ADR 0008: Studio owns transcripts. `transcripts.rs::sync` reads
`…/session/{id}/stream?startIndex={synced+1}&includeTailIndex=1&streamControlVersion=1`, buffers up
to 16 MiB, drops control lines and redacts, then inserts into `conversation_events(conversation_id,
generation, harness_index)` and advances `synced_index`. `history_with` calls `sync` *before every
read*: `Freshness::Required` for `history_as`, which is used by `discovery_ask`/`discovery_status`,
MCP Events, and minion reconciliation; `BestEffort` for the web route. It then returns **all**
stored events (refusing above 2 MiB) after `distinct` by `meta.id`.

A background `sync_due` copies one recently active session per tick. It runs **in the same serial
loop as team dispatch and lifecycle reconciliation, one conversation per ~1 s**
(`studio/server/src/main.rs:91-105`).

### 2.4 Resume after restart or lost connection [V]

- **Studio restart mid-send:** the `backend_operations` row stays `dispatching` until its lease
  expires (80 s), then a same-ID retry re-sends with the same `deliveryId` (deduplicated by Adam).
  If no one retries, the row stays `dispatching`/`unknown` and **blocks every other message to that
  conversation** (the `uncertain` check).
- **Harness process restart:** Adam resumes the turn and Studio's next sync sees the events.
- **Sandbox replaced:** detected lazily, when a sync or send gets 404 or the route binding has
  changed (`Generation::replaced`). The generation ends, and the next send starts a new session
  seeded with ≤12 000 characters of recent turns (`transcripts::seed`).
- **Lost client:** the web chat re-polls history every 3 s and re-opens a proxied live stream
  (`useAgentConversation.ts`). MCP clients re-call `discovery_status`.

### 2.5 Long turns, tools and progress [V]

Turn state is *inferred* from the transcript:

- `chief.rs::status` takes the slice after the first `message.received`.
  - `turn.failed`/`session.failed` → `failed`.
  - Pending channel requests → `input_required`.
  - The last event is `session.waiting(next-user-message)` with a `message.completed` →
    `completed`.
  - Otherwise `working`.
- `progress()` counts `step.completed` and the last three `action.input.appended` tool names.
- Delivery uses `team_work.rs::observed_lifecycle`, which counts `message.received` against
  delivered messages and takes the last lifecycle event.

### 2.6 Input requests [V]

`input.requested` → `presentation::channel_requests` (with authorization proofs, see
`presentation/inputs.rs`) → `discovery_reply`/`chief.update` → `channel_reply` with a
deterministic `mcp-answer-…` operation. PR #457 maps transcript turns to asks by recomputing
Adam's namespaced delivery ID (`presentation::eve_delivery`, which hashes Adam's private
`eve:create-session:v1` derivation), even though the 202 receipt already returns it.

### 2.7 Cancellation [V]

None for Discovery: `chief.cancel` returns `Conflict("Cancelling a running Discovery agent turn is
not supported yet")`. Adam's `/cancel` is unused by Studio.

### 2.8 Concurrency [V]

- A Postgres advisory lock serializes sends per conversation.
- The "uncertain" check refuses a new message while another is unconfirmed.
- Adam serializes per run.
- Read concurrency is unbounded per conversation. Each held ask, Events sweep, chat tab and
  background tick issues its own harness read.
- MCP operations take a dedicated Postgres connection and one of **8 process-wide shared guard
  slots** (`try_acquire`, so a full set fails fast with "Agent operations are busy"), and every
  held-ask re-read opens a new connection (`studio-identity/src/agent_access/mod.rs`
  `connection_guard`).

### 2.9 The `discovery_ask` hang: what the code says

Path [V]:

1. `system_mcp/server.rs` picks `wait = ASK_WAIT_WITH_PROGRESS (600 s)` if the request carries
   `_meta.progressToken`, else `ASK_WAIT (50 s)`.
2. `external_agents::call` runs `perform(chief.start)` (send + one `history_as`).
3. `chief::settle` sleeps 1 s and re-reads (guard + grant + `chief.get` → `history_as` → harness
   sync → full transcript → reduce) until not `working` or past the deadline.

Findings:

- **The stream read does not hold the lease (refutes the brief) [V in Adam source].** Studio always
  sends `includeTailIndex=1`. Adam then bounds the body to the events up to the tail it read at
  open, and returns immediately when there are none (`request.rs:692`, test
  `stream_event_limit(Some(9), Some(4)) == Some(0)`). Studio not stopping at the
  `x-eve-stream-tail-index` header is harmless because the server already closes there. This only
  holds if every hop honors the query. Studio calls the owner URL or the minion/workspace route
  directly, and I found no Studio-side proxy that rewrites it (`clients.rs`
  `conversation_request_with_attributes`) [V]. An OpenShell or ingress hop in between was not
  inspected [I].
- **The likely hang causes, in order [I, each consistent with the code]:**
  1. **Progress-token clients wait up to 10 minutes.** If the client sends a `progressToken`, the
     call is held for 600 s and answered over SSE. A client that does not render progress, or an
     ingress that buffers SSE (so the progress notifications never arrive), sees a call that "hangs
     right after send".
  2. **The deadline is not a bound.** `settle` checks the deadline only before sleeping. The last
     re-read starts up to 50 s in and is unbounded (harness HTTP timeout 75 s, guard connect,
     `statement_timeout` 30 s per statement). The first `perform(chief.start)` is also inside the
     budget and includes session prewarm plus up to 20 s of `session_not_ready` retries. A 60 s
     client timeout can therefore fire with no answer.
  3. **Sleeping or waking workspace.** Send and every re-read hit the workspace sandbox; while it
     wakes, each call can wait up to the 75 s client timeout (5 s connect).
- **"Working for hours" [V].** `status()` returns `working` whenever the slice after
  `message.received` lacks a terminal event, and also when there is **no `message.received` at
  all**. So:
  - an ask whose delivery is stuck `unknown`/`dispatching` (Studio restarted mid-send),
  - or whose session ended with the sandbox,
  - or whose events are never synced (`sync_due` only considers sessions active in the last hour),

  reports `working` forever. PR #457 patches this with time thresholds (`STALLED_AFTER = 10 min`,
  `LOST_AFTER = 60 min`) and extra joins against `backend_operations` and `conversation_sessions`.

### 2.10 Delivery (thread minions) [V]

- Messages go to `internal/channels/work/session/{id}` in the minion sandbox
  (`apps/agent/src/channels/work_continuation.rs`).
- That route admits a continuation **only at an idle boundary**: the last event must be
  `session.waiting(next-user-message)`, and the send uses `turnPolicy: Queue`. Before sending it
  calls back to Studio twice (`request_work` fence/validate).
- Its `/stream` is **not** Adam's live stream. It builds a bounded snapshot `start..=tail` in
  memory (5 s per event, 2 MiB cap) after a signed callback to Studio, so each history read is
  two Studio round-trips plus a full rebuild.
- Results come back **explicitly** through tool callbacks: `team.complete` (`team_work/completion.rs`),
  coding attempts, questions. Only quiescence before suspension (`minion.rs::reconcile_one` →
  `observed_lifecycle`) and `team.get` state rely on transcript inference.

### 2.11 Other docs drift found [V]

- `apps/studio/docs/agent-workflow-protocol.md` says `discovery_status` "Reads stored state". It
  syncs from the harness first (`Freshness::Required`).
- `useAgentConversation.ts` opens the live stream at `startIndex=events.length`. That count spans
  all generations and is deduplicated by `distinct`, while the harness index is per generation. So
  after a generation change or a deduplicated re-delivery, the live stream can skip or repeat
  events [I].

## 3. Differences, and what exists only to compensate

| Concern | `~/dev/studio` | oss-system | Root difference |
| --- | --- | --- | --- |
| Who knows a turn's state | The worker, which writes `processing → completed/failed` on the user item | Nobody records it; Studio reduces a copied log on each read | Remote harness and no turn record |
| History write | Runner writes rows once | Harness writes its log; Studio copies on every read + background | Copy is required (sandbox loss), but *pull-on-read* is not |
| Waiting | Poll rows (500 ms) for 20 s, then `pending` | Re-sync from harness and re-reduce the full transcript every 1 s for 50/600 s | Polling a remote system instead of a local projection |
| Liveness | Job stall detection (lock expiry) → redeliver or fail explicitly | Time-based guesses (PR #457), `last_activity_at`, "idle" = 15 min quiet (`current_owner.rs`) | Studio does not observe the harness continuously |
| Duplicate sends | Not idempotent (weakness) | Idempotent at two layers: `backend_operations` *and* Adam `deliveryId` | Studio re-implements uncertainty Adam already resolves |
| Mid-turn message | Queue (or supersede in rooms) | Chief: Adam default *steer*; Delivery: refused unless idle | Unset policy |
| Cancel | Abort signal | None (Discovery) | Adam `/cancel` unused |

Mechanisms that exist **only because Studio infers state by re-reading**, and could go:

1. **Sync-on-read** in `history_with` (`Freshness::Required`). Every status, Events and lifecycle read
   is a harness HTTP call.
2. **The held-ask poll loop** (`chief::settle`, `ASK_RECHECK`, a guard and a new PG connection per
   second) and the full-transcript reload per tick.
3. **Transcript reducers** `chief::status`, `chief::progress`, `team_work::observed_lifecycle`, and
   PR #457's `liveness.rs` (`Facts`, `Verdict`, `STALLED_AFTER`, `LOST_AFTER`, `Deliveries::ask/later`).
4. **The MCP Events sweep** re-running `chief.get` (another harness sync) for every changed invocation
   every 5 s, holding a grant guard across the batch.
5. **`presentation::eve_delivery`**, re-deriving Adam's private delivery-ID hash.
6. **The serial `sync_due` slot in the dispatch loop**, plus `adopt` and the one-hour activity window.
7. **The "reconcile the previous message first" refusal** and long-lived `unknown` operations. Adam
   dedupes `deliveryId`, so an uncertain send is resolved by resending the same ID.

Things that are **not** compensation and must stay:

- **Studio-owned transcripts** (sandbox replacement loses `adam.db`).
- **Generations and seeding.**
- **Authorization proofs** for input requests.
- **The redaction step.**
- **`backend_operations` as the client-facing idempotency record.** It maps a client key to a
  request hash and receipt.
- **Leased streams themselves.** They are a sound way to keep a live follow bounded behind proxies;
  the waste is in how often Studio opens them, not the lease.

## 4. Recommendation

### 4.1 Techniques to borrow

1. **One follower per active session, writing a projection** (from `~/dev/studio`'s Managed Agents
   consumer and Adam's own client).
   - A Studio task holds a Postgres-leased claim per active `conversation_sessions` generation
     (`FOR UPDATE SKIP LOCKED` + lease column, like `sync_due`, so any replica can take it).
   - It follows `…/stream?startIndex={synced+1}&streamControlVersion=1` live, reconnecting
     from the cursor on lease end, exactly like `adam-client`'s `follow_stream_iterable`.
   - It appends each event to `conversation_events` as it arrives (redacted, as today).
   - **Every read serves Postgres only.** The follower is the only thing that talks to the harness
     for history.
2. **An explicit turn record, keyed by the delivery** (from `~/dev/studio`'s item status).
   - New `conversation_turns(conversation_id, delivery_id, operation_id, state, result_event,
     error, input_request_ids, accepted_at, settled_at)`.
   - The send inserts it as `accepted`, using the 202's `deliveryId` rather than a re-derived hash.
   - The follower advances it from events carrying that ID in `meta.deliveryIds`:
     - `turn.started` → `running`;
     - `input.requested` → `input_required`;
     - boundary `session.waiting` after `message.completed` → `completed`;
     - `turn.failed`/`session.failed` → `failed`;
     - `turn.cancelled` → `cancelled`.
   - Lifecycle facts close it **when they happen**:
     - generation ended (`transcripts::end`) → `failed(session_ended)`;
     - operation `rejected` → `failed(not_delivered)`.

     This is event-driven, not timer-driven.
3. **Wait on the record, not the harness.**
   - The follower issues `NOTIFY conversation_turn, '<conversation>'` when a turn row changes.
   - `discovery_ask` does `LISTEN` + one indexed `SELECT` with a hard `tokio::time::timeout`
     around the *whole* wait, including the send. That makes the 50 s budget real.
   - MCP Events and the web chat use the same notification instead of 5 s and 3 s polling.
4. **Resolve uncertain sends by resending, not refusing.** Adam dedupes `deliveryId` within the
   session, so a `dispatching`/`unknown` operation is reconciled by re-POSTing the same body. The
   resend gets a 202 either way. Keep the refusal only across a generation change, where the old
   session's dedupe set is gone.
5. **Set the turn policy explicitly.** Use `Queue` for MCP asks (an ask is a unit of work), and decide
   `Steer` vs `Queue` deliberately for Chief chat. Use Adam's `/cancel {turnId}` to implement
   `discovery_cancel` (see §4.2).
6. **Keep the client-facing shape `~/dev/studio` uses**: hold briefly, return `working` with a poll
   hint, and offer an optional push (MCP Events). That shape is right for MCP clients. Only the
   server side changes.

Do **not** borrow:

- the AI SDK UI stream / verbatim passthrough idea (`~/dev/studio` does not do it either, and MCP
  tool results are not streams);
- BullMQ redelivery or in-process checkpoints (Adam already gives durable turns);
- non-idempotent sends;
- Redis locks (Postgres leases are already the pattern here).

### 4.2 Discovery (`discovery_ask` / `discovery_status`, Chief chat)

- **`discovery_ask`:**
  - `begin` the operation and send with the existing `deliveryId`;
  - insert the `accepted` turn and wake the follower;
  - `LISTEN` until the turn leaves `accepted|running`, or until `min(client budget − margin, 45 s)`
    measured from request start.
- **`discovery_status`:** one indexed read of `conversation_turns` (+ `progress` from the last few
  stored events of that turn).
- **`discovery_reply`:** unchanged (proofs stay), but the turn goes back to `running` from the
  follower's `input.resolved`.
- **`discovery_cancel`:** `POST …/cancel {turnId}`, using the `turnId` the follower recorded from
  `turn.started`.
- **Progress-token path:** keep it, but cap it, for example at 120 s, and document that progress
  needs unbuffered SSE through ingress.
- **Chief chat UI:** serve history from Postgres and stream new events from the follower's
  notifications (or keep the proxied live stream, but start it from a *per-generation* cursor that
  the API returns). Drop the 3 s history poll.

### 4.3 Delivery (thread minions)

- Keep explicit result callbacks (`team.complete`, attempts, questions); they are already the
  `~/dev/studio`-style "runner writes the record".
- Run the same follower over the minion's session. This needs a **live** work stream: either expose
  Adam's leased stream on the work channel (with the same signed scope check once per connection,
  not per read) or let the minion push events to Studio.
- Replace `observed_lifecycle` with the turn record. Quiescence = no turn in `accepted|running`.
- Steering (`thread_steer`) already queues at the idle boundary. With turn records, the "not
  waiting for continuation" refusal can become "queued; will deliver at the boundary".

### 4.4 What this deletes

`Freshness`, sync-on-read in `history_with`, `chief::settle`/`ASK_RECHECK`, `chief::status` and the
reducer half of `chief::invocation`, `team_work::observed_lifecycle`, all of PR #457's
`chief/liveness.rs` (and its Events triggers on silence deadlines), `presentation::eve_delivery`,
`transcripts::sync_due`/`adopt` in the dispatch loop, the `uncertain` refusal for same-generation
sends, the web 3 s history poll, and the Events sweep's per-invocation harness reads. Roughly
1,000+ lines including PR #457 [I, estimated from file sizes].

### 4.5 Constraints that make a straight copy wrong

- **Adam is the history writer, inside the sandbox.** Studio cannot write history "in the runner"
  as `~/dev/studio` does. The follower is the closest equivalent, and the copy (ADR 0008) remains
  mandatory because `adam.db` dies with the sandbox.
- **OpenShell sandboxes and sleep.** A follower must not keep a workspace awake. Follow only
  generations with an open turn, plus a short grace period after the boundary. Before sleep, keep
  `sync_project`'s final catch-up (a bounded `includeTailIndex` read).
- **Sandbox generations.** Turn records belong to a generation. Ending a generation must close its
  open turns. Dedupe by `deliveryId` does not survive a new session, so a resend across
  generations is a *new* delivery (keep the current re-send-with-seed path).
- **Authorization proofs.** Every send and stream open carries a signed `x-studio-assertion` scoped
  to an actor. The follower runs as the conversation owner (as `sync_conversation` does today) and
  must stop on revocation. Readers still re-check access on every read. Input-request proofs stay
  as they are.
- **Replicas with no server sessions.** MCP is stateless (`rmcp`, no server sessions), and a held ask
  can land on any replica. Follower ownership must be a Postgres lease, not process memory.
  `LISTEN/NOTIFY` works across replicas because they share one database.
- **Connection budget.** The pool is 12 connections, plus dedicated guard connections capped at 8.
  Use one `LISTEN` connection per replica, fanned out in-process, not one per waiting ask.
- **The work channel is not Adam's stream.** Delivery needs a channel change in `apps/agent` before
  it can be followed live.

### 4.6 Phased plan

| Phase | Change | Deletes | Risks / checks |
| --- | --- | --- | --- |
| 0 — stop the bleeding (small PR) | Wrap the whole held ask in `tokio::time::timeout` from request start; cap progress-token waits; log per-phase timings (send, first read, each re-read). Use the 202 `deliveryId` instead of `eve_delivery`. | `eve_delivery` | Confirms or refutes §2.9 causes in staging. No schema change. |
| 1 — turn records | Migration: `conversation_turns`. Send inserts `accepted`; `transcripts::end` and `operations::finish(rejected)` close turns; the existing `sync` updates turn state from copied events. `discovery_status` reads the record. | `chief::status`, PR #457 liveness (do not merge its heuristics) | One migration per PR. Backfill open MCP asks as `accepted`. Event ↔ delivery mapping must use `meta.deliveryIds` (verify on a live Adam that it carries the 202's ID, §6). |
| 2 — follower + notify | Leased per-generation follower in its own task (not the dispatch loop). `NOTIFY` on turn change; `discovery_ask`, Events and the web chat `LISTEN`. History reads become Postgres-only. | `Freshness`, `settle`, `sync_due`/`adopt`, Events per-invocation harness reads, the web 3 s poll | Workspace sleep interplay; lease takeover on replica death; backpressure on the 16 MiB bound; reconnect storms after a deploy (jitter). |
| 3 — Delivery | Live work-channel stream (in `apps/agent`) or minion push; follower over minion sessions; turn records drive quiescence and `thread_status`. | `observed_lifecycle` | Cross-repo change in `apps/agent`; signed scope per connection; minion generation revocation must stop the follower. |
| 4 — policy and cancel | Explicit `turnPolicy`; `discovery_cancel` via Adam `/cancel {turnId}`; resend-same-`deliveryId` reconciliation for `unknown` operations. | The `uncertain` refusal (same generation) | Product decision for Chief chat steer vs queue. |

## 5. Verified vs inferred

**Verified by reading:**

- Every oss-system path cited in §2, at `4e9716d9`.
- Adam's stream bounding, lease, heartbeat, default `Steer`, `seen_delivery_ids` dedupe, and 202
  semantics (in the Adam checkout, with my own reads of `request.rs` and `session.rs` plus a
  sub-agent's survey).
- The `~/dev/studio` claims spot-checked directly:
  - `ToolLoopAgent` (`agent.ts:3`);
  - `askHamsterWaitBudget = 20 * time.Second` and the duplicate-turn warning (`chat.go:81,351`);
  - `saveStep` checkpoints (`sdk.ts:2708`);
  - the `SET NX` thread lock (`thread-queue.service.ts:378`);
  - no AI SDK UI stream helpers in source.
- The other `~/dev/studio` rows come from a sub-agent's read with file citations, and are
  consistent with the spot checks.

**Inferred:**

- The ranking of hang causes.
- That `meta.deliveryIds` on events equals the 202's echoed `deliveryId` (PR #457 relies on the
  namespaced form, which suggests it does).
- No intermediary rewriting stream query parameters.
- The web cursor bug.
- Line counts.

## 6. Not run, and what would settle it

No local runtime test was run. A meaningful reproduction needs a running Adam sandbox plus Studio
and an MCP client, and the brief forbids touching shared stacks. Unit-level reproductions would
only restate what the code reading shows. To settle the open points on a disposable stack:

1. **Hang:** call `discovery_ask` twice, with and without `_meta.progressToken`, with phase timings
   from step 0. Then repeat with the workspace asleep.
2. **Delivery-ID mapping:** send with a known `deliveryId` and check that `meta.deliveryIds` on
   `message.received` and `session.waiting` equals the 202's `deliveryId`.
3. **Stream bound through the real route:** `curl` the workspace route with `includeTailIndex=1` at
   the tail and confirm it closes in milliseconds, not 60 s.
