# Harness comparison: Studio ↔ Adam vs `~/dev/studio`

The investigation, and the first change it recommends, implemented in the same branch (§4.3).

| Source | Revision examined |
| --- | --- |
| oss-system (this repo) | `4e9716d9` (branch `maxtuzz/harness-comparison`, = `main` at start) |
| PR #457 (`maxtuzz/mcp-client-guidance`) | read before merge; merged into `main` (`fa4f8fb2`) while this branch was open, and the implementation (§4.3) is rebased onto it |
| Adam (`gethamster/adam`) | `0ea9cbb` (`~/.cargo/git/checkouts/adam-c9f7bafe1e81d11a/0ea9cbb`, the rev `apps/agent` pins) |
| `~/dev/studio` | `f2dd19c565` (branch `dev`) |

Legend: **[V]** verified by reading the code at those revisions; **[I]** inferred (code shape, docs,
or reasoning) and not exercised. §5 lists what was also verified by running isolated tests, and §6
what still needs a deployed tenant.

## TL;DR

- **The diagnosis holds.** Studio sends a message to Adam (202), then *infers* the turn's state by
  re-copying Adam's event log and re-reducing the whole stored transcript: every second per held
  `discovery_ask`, every 5 s per MCP Events subscription, every 3 s per open chat tab, and on every
  status read. PR #457 adds time-based guesses ("stalled" after 10 min, "lost" after 60 min) on
  top. None of that is needed to get a reply.
- **`~/dev/studio` reads the model's stream in flight.** Its worker consumes the AI SDK
  `ToolLoopAgent` stream on the backend part by part (`createStreamConsumption`) and acts on each
  part as it arrives: rows, progress, tool chips, the final text. Nobody re-reads anything to learn
  that the turn ended. (It does not pass the stream verbatim to clients and does not use the AI SDK
  UI layer; its MCP `ask_hamster` still holds 20 s and returns `pending`, the same client shape as
  `discovery_ask`.)
- **Adam already gives Studio the same thing.** Its session stream is an append-only, indexed log
  of exactly those parts (`message.appended`, `action.input.appended`, `input.requested`,
  `turn.failed`, `session.waiting`...), with a leased live read that heartbeats every 10 s. Adam's
  own client gets a reply by *send, then read the session stream from the cursor until the turn
  boundary*. Studio should do the same inside the request that is waiting, with no separate
  process.
- **The brief's hang hypothesis is mostly refuted.** With `includeTailIndex=1` Adam closes the read
  at the tail (immediately when nothing is new), so the transcript copy does not sit on the 60 s
  lease. The likelier hang causes were the 600 s progress-token wait and the unbounded final
  re-read past the 50 s deadline (§2.9). On the local `cargo dev` stack a third cause showed up and
  was the decisive one: Adam stamps events with a delivery ID it mints, not the one Studio sent, so
  PR #457's turn matching never found the ask's turn and every ask stayed `working` until the
  one-hour verdict, even after the turn had failed (§5, fixed here).
- **Keep the Postgres copy, but write it in flight.** It is the history of record because the
  sandbox is not: a woken or lost workspace can come back as a different sandbox, the UI must show
  history while the workspace sleeps, and the agent can write to its own sandbox. It no longer has
  to be re-read to learn anything.
- **Implemented in this branch (§4.3):** `discovery_ask` reads its turn live and stores events as
  they arrive. It answers the moment the turn settles, reports the running tool as progress, bounds
  every harness call by its deadline, and fails at once when the session is lost (using #457's
  `session_ended` verdict, now reached the moment the read sees the loss). The background copy left
  the team dispatch loop, and the chat UI stops polling while its live stream is open.

---

## 1. How `~/dev/studio`'s harness works

The conversational agent is a NestJS service (`apps/ai`). The HTTP send enqueues a BullMQ job. A
worker runs an AI SDK `ToolLoopAgent` (`ai@7.0.148`), consumes its stream on the backend as parts
arrive, and writes everything to Supabase Postgres while the turn runs.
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
Chief chat messages sent mid-turn steer the running turn [V by composition]. That is the intended
behavior for chat.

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
| Mid-turn message | Queue (or supersede in rooms) | Chief: Adam default *steer* (intended); Delivery: refused unless idle | Delivery channel admits only at a boundary |
| Cancel | Abort signal | None (Discovery) | Adam `/cancel` unused |

Mechanisms that exist **only because Studio infers state by re-reading**, and could go:

1. **Sync-on-read** in `history_with` (`Freshness::Required`). Every status, Events and lifecycle read
   is a harness HTTP call.
2. **The held-ask poll loop** (`chief::settle`, `ASK_RECHECK`, a guard and a new PG connection per
   second) and the full-transcript reload per tick.
3. **Transcript re-reduction and time-based liveness**: `team_work::observed_lifecycle` re-reducing
   the whole transcript, and the silence thresholds in PR #457's `liveness.rs` (`STALLED_AFTER`,
   `LOST_AFTER`). Reducing *one turn's* events to a status stays useful; re-doing it every second
   against a fresh copy does not.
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

### 4.1 Read the turn in flight, in the request that waits

The request that is waiting for a reply reads the session's stream itself, from Studio's cursor,
and acts on each event as it arrives. This is what `~/dev/studio`'s worker does with the AI SDK
stream and what Adam's own client does with the session stream. No follower service, no
notification bus and no turn table are needed:

1. Send (202), as today.
2. Open Adam's leased live read from the conversation's cursor (`synced_index + 1`).
3. For each batch of events: store it in `conversation_events` (advancing the cursor), then
   - a tool starting → a progress notification naming it;
   - an event that can settle the ask (`message.completed`, `session.waiting`, `input.requested`,
     `turn.failed`, `session.failed`, `turn.cancelled`, ...) → evaluate the ask once;
   - a heartbeat → keep-alive progress; every 10 s re-check the grant;
   - a 404 → the session is gone: end its generation and fail the ask now.
4. On lease end, reopen from the cursor. Stop at the turn's end or the deadline. Every harness call
   is bounded by the deadline, which makes the 50 s budget real.

The same pattern serves the chat UI. Its live stream already passes Adam's events through as they
arrive; it only needed the right cursor and to stop polling history while it is open.

What reading in flight makes possible that re-reading could not:

- **Instant outcomes.** Failure and input requests return the moment they are emitted.
- **Real liveness instead of guesses.** An open read that heartbeats every 10 s *is* proof the
  session is alive; a 404 is proof it is gone. PR #457's `STALLED_AFTER`/`LOST_AFTER` thresholds
  answer a question the stream already answers.
- **Delivery confirmation for free.** The ask's `message.received` arriving on the read confirms
  the send landed (a follow-on for `unknown` operations; see §4.4).
- **Useful progress.** Tool names as they start instead of "The Discovery agent is working."
- **Structured results.** Adam accepts `outputSchema` and emits `result.completed`; passing the
  schema through would replace prompt-appended JSON instructions and fence parsing (not verified on
  the agent; follow-on).

### 4.2 Keep the Postgres copy, written as events pass

Studio's copy (ADR 0008) stays as the history of record. It is not needed to *get* a reply; it is
needed because the sandbox is not durable, and a volume for `.adam/adam.db` would not fix that:

- **The sandbox is replaced, not resumed.** Waking a suspended or lost workspace accepts a
  *different* sandbox and records the old one in `replaced_sandbox_ids`
  (`team_work/workspace.rs` `workspace_activate`) [V]. A lost sandbox may never return.
- **History must be readable while the workspace sleeps.** Postgres serves it without waking
  compute.
- **The agent can write to its own sandbox.** A transcript outside it is the trustworthy record,
  and Studio redacts it before storing.
- **A volume would buy nothing we need.** The one thing it adds is resuming a turn cut off by
  sleep, but a workspace only sleeps after a quiet period during which every callback counts as
  activity (`idle_one`), so no turn is running then. Conversation continuity across a replacement
  already works through generations and seeding.

What changes is *how* the copy is written: the in-flight reader stores events as they pass.
A low-rate catch-up remains for turns nobody is reading (a client that left; the copy before a
workspace sleeps), now on its own task instead of inside team dispatch.

### 4.3 Implemented in this branch

| Change | Where |
| --- | --- |
| `transcripts::Live`: leased live read from the cursor; stores each batch as it arrives; reopens on lease end; reports `Lost` on 404 and ends the generation; every harness call bounded by the caller's deadline. `stream_request`/`store` shared with the bounded `sync`. | `apps/studio/server/src/integrations/conversations/transcripts.rs` |
| Held `discovery_ask` waits on `Live` instead of re-reading every second: re-reads (fresh guard, grant and authorization) only on events that can settle the ask, on loss, or every 10 s while quiet; reports the running tool as progress. | `external_agents.rs` `call`; `external_agents/chief.rs` `settle`, `signal` |
| Catch-up copy (`sync_due`) runs on its own task, not inside the team dispatch loop. | `apps/studio/server/src/main.rs` |
| (Landed on main separately while this branch was open: history returns `streamCursor` and the chat UI merges its live stream by `meta.id`; this branch dropped its own `streamIndex` for it.) | `conversations.rs` `history_with`; `web/src/useAgentConversation.ts` |
| An ask finds its turn when the agent mints its own delivery IDs: an exact match on the ID Studio derives first, otherwise Studio's n-th delivery is the n-th ID the agent recorded receiving. | `external_agents/chief.rs` `received_ids`; `chief/liveness.rs` `Deliveries::recorded` |
| Protocol doc: live progress, and that status copies before reading. | `apps/studio/docs/agent-workflow-protocol.md` |

No migration. The MCP tool names, arguments and result shapes are unchanged; progress messages
and `error.reason` are additive.

### 4.4 Follow-ons (not in this branch)

- **Status reads still copy twice.** `chief::invocation` syncs the transcript, and
  `presentation::capture_native_inputs` syncs it again [V: measured as two bounded reads per status
  read in the held-ask smoke]. Pass the events already read.
- **Resolve `unknown` sends by resending.** Adam deduplicates `deliveryId` within a session
  (`seen_delivery_ids`), so an uncertain operation can be re-POSTed with the same body instead of
  blocking the conversation ("Reconcile the previous agent message..."). The `message.received` on
  the live read confirms it. Keep the refusal across a generation change.
- **One delivery ID end to end (Adam).** Adam's 202 echoes the `deliveryId` Studio sent, dedupes on
  `eve:browser:<hash>` of it, and stamps events with a third ID it mints per inbound message
  (`adam-channel/src/delivery_metadata.rs`). Stamping the derived ID, or returning the minted one in
  the 202, lets Studio drop both `eve_delivery` and the order-based match added here. The same
  mismatch makes `presentation::native_respondent` unable to attribute a native question to its
  asker by delivery ID; it fails closed ("no exact human delivery binding").
- **`discovery_status` can read briefly in flight too**, from the stored cursor, instead of one
  bounded catch-up per call.
- **Delivery.** The work channel's `/stream` is a bounded snapshot built in `apps/agent`
  (`work_continuation.rs`) with two signed callbacks per read. Expose Adam's leased live read there
  (scope checked once per connection), then replace `team_work::observed_lifecycle` and the
  quiescence re-reads with the same in-flight reader. Explicit result callbacks
  (`team.complete`, attempts, questions) stay.
- **MCP Events** can stop re-running `chief.get` for every changed invocation; the stored status a
  held ask or catch-up writes is enough.
- **PR #457's heuristics (merged).** Keep its error shapes, `continueInvocationId`, Studio links
  and the fact-based verdicts (`session_ended`, `not_delivered` on refusal). The time-based ones
  (`STALLED_AFTER`, `LOST_AFTER`, and the Events silence deadline) can go once uncertain sends are
  resolved by resending and turns nobody reads are caught up promptly; a held ask no longer
  depends on them.
- **`discovery_cancel`** via Adam's `POST .../cancel {turnId}` (the read sees `turn.started`).
- **Progress-token wait.** 600 s is safe now that progress names real work every step and at least
  every heartbeat, but it still depends on ingress not buffering SSE; verify on a deployed tenant.

### 4.5 What this deletes, now and after the follow-ons

Now: the one-second `ASK_RECHECK` re-read loop and its per-second guard connection, the coupling of
transcript copies to team dispatch, and the chat's history polling while streaming.

After the follow-ons: the duplicate sync in native inputs, the `uncertain` refusal for
same-generation sends, `eve_delivery`, PR #457's liveness heuristics, `observed_lifecycle`, and the
Events sweep's harness reads.

## 5. Verified vs inferred

**Verified by reading:**

- Every oss-system path cited in §2, at `4e9716d9`.
- Adam's stream bounding, lease, heartbeat, default `Steer`, `seen_delivery_ids` dedupe, and 202
  semantics (in the Adam checkout, with my own reads of `request.rs` and `session.rs` plus a
  sub-agent's survey).
- That a woken or lost workspace can be activated as a different sandbox (`workspace.rs`).
- The `~/dev/studio` claims spot-checked directly:
  - `ToolLoopAgent` (`agent.ts:3`);
  - `askHamsterWaitBudget = 20 * time.Second` and the duplicate-turn warning (`chat.go:81,351`);
  - `saveStep` checkpoints (`sdk.ts:2708`);
  - the `SET NX` thread lock (`thread-queue.service.ts:378`);
  - no AI SDK UI stream helpers in source.
- The other `~/dev/studio` rows come from a sub-agent's read with file citations, and are
  consistent with the spot checks.

**Verified by running (isolated Postgres 17 and RustFS containers, mock Adam):**

- `postgres_held_ask_reads_the_turn_as_it_runs` (new): a held ask whose answer arrives after a
  live lease ended returns `completed` in well under the old cadence, reports
  "running system_orient", stores all six events as they arrived, adds no harness reads during a
  2.5 s quiet turn, returns `working` at its deadline, and returns `failed`/`session_ended` within a
  second of the sandbox being replaced.
- `postgres_history_and_continuation_survive_workspace_replacement` (extended): the live reader
  stores events in order across a lease end with no repeats, returns at its deadline, reports a
  lost session and ends its generation; history returns the live cursor.
- #457's `postgres_lost_and_ended_asks_fail_with_recovery` and the Events smoke still pass on the
  rebased branch.
- `settle` unit tests: only decisive events re-read; the deadline bounds a silent read and a
  hanging re-read; a lost session re-reads once and stops.
- Studio `cargo fmt`, `clippy -D warnings`, workspace tests, the full `check.sh --database` suite
  (68 passed on the rebased branch), and the web tests (258) and build.

**Verified on the local stack (`cargo dev` from this branch: Studio, Chief in an OpenShell team
workspace sandbox, Adam at the pinned revision; MCP calls as the fixture's `client-a` grant):**

- **The delivery-ID assumption was wrong.** The first `discovery_ask` (with a progress token) sent
  `deliveryId` `<actor>:mcp-invocation-…-start`; Adam's 202 echoed it, but every event carried
  `meta.deliveryIds: ["c28d697c-…"]`, a UUID Adam minted. The turn failed after 2 s
  (`turn.failed`, `session.waiting`, both stored by the live read within a second), yet the held ask
  kept reporting "working" for over two minutes until stopped: `turn_range` never found the ask's
  turn. The same holds on main, where status would have stayed `working` until `not_delivered`
  after an hour.
- **After the fix** a new ask returned `failed` with the turn's error 2.1 s after it was sent.
  Studio recorded each event 50 to 650 ms after Adam emitted it (`meta.at` vs `recorded_at`).
- **Sandbox replacement.** Restarting the stack left the workspace's sandbox `Failed`; the owner
  replaced it (generation 6) and Studio ended the first conversation's session as
  `sandbox_replaced`. While the workspace was down, `discovery_status` returned `unavailable`
  ("Agent history could not be read", from the required sync) and a new ask returned a retryable
  `unavailable`; once it was back, the same-key retry delivered, and `discovery_status` on the first
  ask answered from Studio's stored copy although its sandbox was gone.
- **Chief chat.** A new personal conversation in Studio returned all seven events with
  `streamIndex: 7` (the stored count plus one, since the session is the conversation's first; main's `streamCursor` now replaces it).
  The chat shows no error for that turn: it failed before the page opened its stream, and the hook
  only surfaces `turn.failed` from the live stream, as on main.
- **Not reached locally:** a turn that completes or runs tools, so live tool progress was verified
  only against the mock. On current main the local stack configures no Studio Vertex access, so
  `budget.policy` returns `{"kind":"unmetered"}` (`intelligence/budgets.rs`) and Chief's Vertex guard
  refuses every model call ("Vertex requires a finite current native model reservation",
  `apps/agent/src/budgets.rs`). Earlier turns on the same stack completed under an older build. This
  is a `cargo dev` model-access gap, separate from this branch.

**Inferred:**

- The ranking of hang causes in the deployed system (§2.9).
- No ingress or OpenShell hop on a deployed tenant buffering the live read (locally it was not).
- Line counts.

## 6. Still to confirm on a deployed tenant

1. **Hang:** `discovery_ask` with and without `_meta.progressToken`, awake and asleep workspace,
   after this branch ships.
2. **Live read through the deployed route:** the leased read reaches Studio unbuffered through the
   tenant's ingress (heartbeats every 10 s). Verified through the local workspace route only.
3. **A completed turn with tools**, once model access works: progress names each tool and the ask
   returns `completed` at `session.waiting`.
