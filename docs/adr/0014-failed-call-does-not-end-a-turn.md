# ADR 0014: A failed call does not end a turn

Status: accepted, 19 November 2026. Step 1 of the [plan](#plan), model-call recovery, is
built: in Adam's harness and protocol, and in the agent's hosted model client. Steps 2 to 4
are not built, and the documents they name describe present behavior until each lands.
Source base: `oss-system` main `b6535e72d`, Adam `ceb7daae`. Number 0013 is taken by the
sandbox runtime plan on the `maxtuzz/runtime-parity-plan` branch.

## Context

A Chief turn on Foundry often ended part way, and Studio reported "Chief stopped after N
step(s)". There is no step limit. Each of those turns ended because one model call failed.

From 15 to 18 November 2026, 41 of 170 Chief turns on Foundry failed, all with
`MODEL_CALL_FAILED`:

| Cause of the failed call | Turns |
| --- | --- |
| The model returned an empty reply (`particle-ai/particle-1` over OpenRouter) | 23 |
| The reply was lost on the way into the sandbox (outcome unknown) | 8 |
| The broker answered 502 (`model_broker_error`) | 5 |
| The broker answered 403 after Studio answered the claim with 503 | 2 |
| The call was aborted, Studio could not start it, or the broker was unavailable | 3 |

On 18 November between 19:00 and 21:20 UTC, about 4% of the model calls of one workspace
failed. A turn of 30 calls then finishes about one time in four. Each cause has its own
repair (`b6535e72d` is one). This record is about the other half: a failure that still
happens must not end the turn.

What happens today:

- **A failed model call.** Adam's harness puts the failure in one of three classes
  (`classify_model_call_error`). `Retry` (a 429, a 5xx) is tried 3 times in about 1.5
  seconds. `Recoverable` (an empty reply, an error without an HTTP status, anything
  unclassified) is reissued once for an empty reply only; then, in a conversation, the
  harness emits `step.failed`, `turn.failed` and `session.waiting` and waits for the
  person to send a message. `Terminal` (most 4xx) emits `turn.failed` and
  `session.failed`: the session ends.
- **An outcome-unknown model call.** When the provider may have received a call whose
  reply did not arrive, the agent fails it so that nothing sends it again
  ([model broker contract](../model-broker-contract.md)): without a status in a
  conversation, which parks the turn, and with 425 in a task run, which fails the task.
- **A failed tool call.** Adam gives the model a `tool-error` with the error's text. For a
  Studio capability that text is `Studio <capability> <status>: <message>. Preserve the
  original operation ID when reconciling.` The `code` and `retryable` fields Studio sent
  are dropped. The turn goes on, but the model gets a sentence, not a result it can act on.
- **Between services.** A caller already knows how far a failed call got: `Unreached`,
  `Unknown` or `Answered` (`system_service_lifecycle::wait`). That knowledge stops at the
  agent; neither the harness nor the model receives it.

The earlier Studio product (`gethamster/studio`) has the precedent for tools: each of its
AI tools returns `{ success: false, error }` with an optional `suggestion`, and the wording
comes from a closed set of model-safe sentences, so provider text never reaches the model.

## Decision

**A failed call is a result.** A model call or a tool call that fails produces a typed
failure, and the turn goes on. A turn stops without its answer in three cases only: the
person cancelled it; it needs a decision that only a person can make (a budget, a
sign-in, an approval), which is a request to the person and not a failure; or its recovery
budget is used up. A failed call never ends a session.

**One failure envelope.** Every failure an agent can meet has this shape:

```json
{
  "success": false,
  "code": "gateway_unavailable",
  "reason": "The sandbox gateway did not answer.",
  "effect": "none",
  "retryable": true,
  "retryAfterMs": 2000,
  "next": "Call the tool again."
}
```

- `code` is from a closed set. A new failure adds a code; it does not write its own
  sentence at the call site.
- `reason` and `next` are fixed sentences for the code, written to the
  [user-messages](../../.agents/skills/user-messages/SKILL.md) rules: what happened, and
  the one step to take. No provider name, upstream text or internal address is in them.
  Diagnostics stay in logs and traces under the same `code`.
- `effect` says whether the action happened: `none` (nothing was done), `unknown` (it may
  have been done), `done` (it was done and only the report failed). It is the `Reach` of
  the service wait, carried up to the reader. A reader repeats a `none` freely, repeats an
  `unknown` only when the action reads or carries an operation ID, and never repeats a
  `done`.
- `retryable` and `retryAfterMs` say whether the same call can succeed later without a
  change.

**A failed tool call goes to the model.** A tool returns the envelope as its result. The
harness uses the same shape for the errors it makes itself (invalid input, a tool that
does not exist). The model reads `effect` and `next` and decides:
call again, take another path, or tell the person. A tool failure does not end a turn.

**A failed model call is recovered by the harness.** No model reads that failure, so the
harness acts on the envelope:

1. A `retryable` failure with effect `none` keeps the short retries of today.
2. When those are used up, and for an empty reply or an `unknown` effect, the harness
   reissues the step: a new model call on the same conversation, with a framework note
   that the earlier call gave no reply and that the work before it stands. This is what
   the empty-reply recovery does once today, and what a person does by sending
   "continue".
3. Each reissue is a new call with a new reservation. The permit of the failed call is
   never used again, so Studio's accounting stays exact. The cost of reissuing after an
   `unknown` effect is at most one call paid twice.
4. Reissues share a budget for the turn: 5 recovered failures, or 3 minutes of waiting in
   total, with pauses that grow from 2 seconds and follow `retryAfterMs`.
5. When the budget is used up, the turn parks as today (`turn.failed`, then
   `session.waiting`) with the envelope in the event. The session stays open.
6. A refusal of the request itself (an invalid request, a configuration fault) is not
   reissued, because the same call fails the same way. It parks the turn with the
   envelope. It does not emit `session.failed`.
7. A decision for a person (a spent budget, a refused admission, a sign-in) stays an input
   request, as today.

**A task run follows the same rule.** A delivery has nobody to ask, so the harness
reissues inside the same budget and then fails the task with the envelope as its output.
The harness does not hand that failure to Adam's durable step retry, so the reissue does
not add a second retry above it. As built, the stated effect does what the status 425 did
(it stopped the durable step retry), and the agent no longer sends 425.

**One layer recovers.** The harness owns recovery of a model call. Studio and the System
MCP do not continue a parked turn on their own; they show the envelope's `reason` and
`next`, and a Discovery ask keeps `progress` and `continueWith`. A second layer that also
waits multiplies the delay, as the service wait already states.

**Ownership.** The envelope type and the recovery policy belong to Adam (protocol and
harness), because every Adam agent needs them. `oss-system` maps its own failures onto
the envelope: Studio capability errors, the hosted model client's outcomes, sandbox and
checkout tools. Fields are added first and old text is removed one release later
([interface-compatibility](../../.agents/skills/interface-compatibility/SKILL.md)).

## Choices made

1. **A call with an unknown outcome is reissued**, in conversations and in task runs.
   This replaces a written rule of the [model broker contract](../model-broker-contract.md):
   "there is no replay of an uncertain model send". The rule protected against paying for
   one call twice. A person who sends "continue" causes the same second call today, later
   and by hand. The contract is rewritten when step 1 of the plan lands.
2. **The budget is 5 recovered failures or 3 minutes for each turn.** At a 4% failure rate
   a 30-call turn meets about one failure, so 5 is generous and still stops a call that
   fails every time. It is tuned from the recovery counts.
3. **Adam owns the envelope and the recovery.** Recovering in `oss-system` only, around
   the model client, was quicker and was not chosen: it leaves every other failure class
   in the harness as it is.

## Plan

1. **Model-call recovery.** In Adam: the reissue, the budget, and no `session.failed` for
   a failed model call. In `oss-system`: the hosted model client reports `effect` and no
   longer hides it in the presence or absence of an HTTP status; move the Adam pin. Of the
   41 failed turns, 36 ended on an empty reply, a lost reply or a broker 502, the failures
   this step is meant to recover. Before the change, confirm what a reissue does with tool
   calls the failed attempt already ran inline: their results must be kept and the tools
   not run again.
2. **Tool envelope.** List every agent tool and Studio capability failure and its present
   text; map each to a code. Studio's error body already has `code`, `retryable` and
   `recovery` for some errors.
3. **What people and clients read.** Studio's failed-turn line and the System MCP's
   Discovery ask show `reason` and `next` from the envelope.
4. **Proof.** A live eval on a `cargo dev` stack that fails a model call in the middle of
   a turn (lost reply, empty reply, broker 502) and passes when the turn still finishes
   and Studio settled each call once.

## What step 1 built

- **Budget.** A turn recovers from 5 failed model calls; the next failure stops it. Pauses are
  2, 4, 8, 16 and 32 seconds, or the failure's `retryAfterMs` when that is longer. The budget
  is kept in session state, because a turn spans many steps.
- **Codes.** `model_reply_empty`, `model_call_outcome_unknown`, `model_call_unavailable`,
  `model_call_failed`, `model_reply_unusable`, `model_reply_filtered`,
  `model_call_not_started`, `model_request_refused`, `model_configuration_invalid` and
  `model_access_refused`. `turn.failed` carries the envelope as `failure`.
- **A failure nobody classified** (no stated effect, no HTTP status) is taken as effect
  `unknown` and reissued.
- **A call that did not start.** The agent reports a call Studio did not admit, and one its own
  45 second wait did not recover, with effect `none` and not retryable
  (`model_call_not_started`). The harness does not reissue it, so only one layer waits. In a
  task run this failure now fails the task; before, Adam's durable step retry ran the step
  again up to three times.
- **Inline tools of a failed call.** The question of the plan had this answer: a call that
  failed after its tools ran returned only the failure, so their results were lost and a retry
  or a reissue ran the tools a second time. This held for calls a person approved (they run
  before the provider is asked) and for inline tools the model called before the reply broke.
  Such a call now returns a step that holds the tool calls and their results, with the failure
  beside it. The step is stored, the failure counts against the budget, and the next model
  call reads the results.
- **A failed task run** still emits `session.failed` after `turn.failed`: the run is over.
  A failed model call emits `session.failed` in no conversation.

## Consequences and limits

- A recovered failure is invisible to the person, so it must stay visible to operators:
  the harness records each reissue with its `code`, and a rising count is the signal the
  failed turns give today.
- A reissue sends the conversation again. The last call of one 24-step turn on Foundry
  sent 88,524 input tokens, of which 86,784 were read from the prompt cache.
- A model that returns an empty reply every time still uses up the budget and parks the
  turn. The choice of model for a workspace is outside this record.
- The causes of the failed calls keep their own repairs: the gateway's sign-in keys, the
  route to the identity provider, Studio's claim after a slow credential export.
- No Studio migration. The envelope is additive on every interface that carries it.
