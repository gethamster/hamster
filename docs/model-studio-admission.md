# Studio model admission

Studio owns connection selection and call accounting; the central trusted broker
owns provider identities, token exchange and provider HTTP. This layer stores no
provider credentials durably. Normal System ingress and the existing signed native broker
callback cannot call the new model claim, authorization or completion routes.

## Operator configuration

Direct OpenShell providers use `STUDIO_PROVIDER_INTERACTIVE_POLICY_JSON` for
finite admission limits without enabling hosted model transport. It accepts the
same policy shape below. `system dev` supplies the example limits when no explicit
provider, hosted, or Vertex admission configuration is present. An operator can
override the local limits with that variable; provider and model selection stays
in Settings → Models.

Hosted instances on AWS use Particle-1 through OpenRouter: `STUDIO_OPENROUTER_BINDING_JSON`
beside the `STUDIO_MODEL_*` values below
([Model broker contract](model-broker-contract.md)). They have no Vertex binding.

The self-hosted profile, and an instance whose blueprint applies the `vertex` provider, use the
brokered Vertex binding (`STUDIO_VERTEX_BINDING_JSON` with
`STUDIO_VERTEX_TRANSPORT=broker`, see [Native Vertex model access](native-vertex-models.md#hosted-and-self-hosted-installations)).
Its `STUDIO_VERTEX_POLICY_JSON` takes the policy shape below. Studio adds the
platform connection from that configuration with a derived id; that page says
which id each profile's broker entry names.

The binding's optional `platform_connection` field has one value, `"derived"`, and
one meaning: the broker serving this installation lists only the derived platform
connection. The hosted blueprint and release setup set it; the standalone runtime
never does, because its host scripts and Studio image update at different
moments. With the field set, Studio refuses a call whose selected Vertex connection
is not the derived one, and refuses to create or enroll a Vertex connection
([details](native-vertex-models.md#platform_connection-in-the-binding)). A Studio
from before the field refuses to start with it, so every hosted release track must
carry the newer Studio before a blueprint emits it. An older Studio that receives
it does not start its new pod; the previous pod keeps serving, and the instance
heals when its track carries the newer Studio. Those last two facts are read from
the tenant blueprint and manager code, not run.

The `STUDIO_MODEL_*` hosted mode carries the authority and policy of the OpenRouter and
Bedrock bindings. Without a binding it serves connections an operator enrolls through the
broker, and the hosted blueprint never sets it that way.
For every instance the platform job (oss-sre's tenant sync) renders, the broker's
entry holds only that instance's derived platform connection, so no operator-enrolled
OpenAI or Anthropic connection is served through the hosted broker for it. An entry
the job cannot render is kept as it was written. The enroll route
below has no hosted caller. The mode cannot run beside the Vertex
binding and requires all three values:

- `STUDIO_MODEL_TENANT_ID`: trusted placement, ASCII letters/digits/hyphen, 1–128 characters.
- `STUDIO_MODEL_BROKER_AUTHORITY`: independent 32–256 printable ASCII secret.
  Inject directly into the Studio Pod from a separate `model-broker-authority`
  Secret's `authority` key. Never put it in `studio-env`, which tenant provisioning
  copies into `native-env`. It must differ from `STUDIO_ADAM_SERVICE_SECRET`.
- `STUDIO_MODEL_INTERACTIVE_POLICY_JSON`: a finite operator policy, for example:

```json
{"max_input_bytes":2097152,"max_output_tokens":16384}
```

**No hourly limit.** A conversation's calls are counted hour by hour, per conversation and per
instance, and never refused for that count. Studio checks one call at a time: its input, the
output tokens it asks for, its output bytes and its 30 minutes. Credit is checked by the
model broker before the call reaches a provider
([broker contract](model-broker-contract.md)). Only built-in coding still has hourly limits
([Coding budget class](#coding-budget-class)).

A turn is stopped only when the agent repeats itself (`apps/agent/src/budgets/stuck.rs`): the
same tool with the same input and the same result, or a failure again. The same refusal from the
same tool also counts, whatever the input (for `bash` the input must be the same, because a
command fails with the same bare exit code for many reasons). Capitals, spaces, punctuation, the
operation ID and the length of a `sleep` make no new input; a number or an ID does. From the
third such step of the turn on, the model is told so in its next call, also when useful steps
stand between them. After 10 in a row the turn ends, its work so far stays, and the person reads "I
stopped because I kept repeating the same step. Tell me what to try next." Each stop writes an
`agent.stuck` event with the tool's name and the count, never its input. Long work with
different steps is never stopped. A result that differs only in an ID, a time or a duration
brought nothing new. Different words that all find nothing are not caught: the guard cannot tell
them from an honest search.

A check on work elsewhere repeats on purpose: a thread, a change, a coding session, a shell
command (`WAITING_TOOLS` names the tools). It has its own limits: the model is told after 10
checks in a row that found nothing new, and the turn ends after 100. A check that is refused
counts as any other step.

`max_input_bytes` (1 KiB–64 MiB) and `max_output_tokens` (1–65536) are required and unknown
fields are rejected. The other fields are optional, so a policy written for an earlier Studio
stays valid and one written for this Studio needs only the two:

| Field | Range | Without it | What it does |
| --- | --- | --- | --- |
| `duration_seconds` | 60–3600 | 3600 | How long one count of a conversation runs, and a coding window |
| `aggregate.window_seconds` | 60–3600 | 3600 | How long one count of the instance runs |
| `max_output_bytes` | 1 KiB–16 MiB | 1 MiB | The output of one coding call. No conversation call reads it |
| `max_calls`, `aggregate.max_calls`, `aggregate.max_input_bytes`, `aggregate.max_output_bytes` | 1–100, 1–10000, 1 KiB–1 GiB, 1 KiB–256 MiB | 20, 200, 64 MiB, 16 MiB | Recorded on the count's row. They refuse nothing |

An earlier Studio requires every field, so keep them all in the policy until no instance can
roll back to one.

One call may take the smaller of `max_input_bytes` and 2 MiB of input, 64000 output tokens at
most (the smaller of that and `max_output_tokens`), 16 MiB of output and 30 minutes, also when
an hour ends while it runs. A larger input is refused with `model_request_too_large`. An empty
request is refused with a generic 403. These are bounded byte limits, with no currency or
exact total-token promise.

Each call reserves its own request size as input bytes (`inputBytes`, the agent's
serialized request), at most the limit above. The broker measures the provider wire body,
which adds provider defaults and can be larger. Then the claim tops the reservation up to
the wire size, at most 2 MiB (a coding call also needs room in its hour). A
reservation for the same request (the same request hash) from the same session
replaces that session's earlier unclaimed reservation for it when that reservation has
more than 60 seconds left, and takes over its expiry, so retrying never extends a hold;
otherwise the earlier reservation keeps its call and stops holding bytes, and the new
one gets a fresh 110 seconds. Every permit, first or retry, can therefore be claimed
for at least 60 seconds after it is issued (the time the broker contract promises), and
the agent's retries while Studio or the broker is unavailable, which start within 45
seconds of the first, hold one reservation and count one call, unless a retry's
replacement runs, after it holds its locks, with 60 seconds (`CLAIM_FLOOR_SECONDS`) or
less left on the earlier reservation: more than 50 seconds into the first reservation's
110 (`UNCLAIMED_LIFETIME_SECONDS`), time spent waiting on a lock included. The cost: a
caller that keeps re-sending a request it never lets be claimed pays one call per 110
seconds or less of hold, and a
reservation left behind by a wait-out that gave up holds its bytes for up to 110
seconds. `permits.rs` asserts at compile time that the floor is at least 60 seconds
and that the lifetime exceeds the agent's wait-out plus the floor. A
claimed reservation is never replaced. A native call claims its reservation at once
with its own size, so it is neither topped up nor replaced; it is also refused above
the current policy's `max_input_bytes`. Two identical requests running at once in one
session would look like a retry: the first would lose its unclaimed reservation, and
its claim would be refused. No caller does that today: Adam and the agent make one
session's model calls one after another. Direct-provider calls are counted in the same
rows by the same rule.

Each call reserves output bytes for what the model writes, by the tokens it requests and
nothing else. Most calls reserve 16 KiB plus 64 bytes per output token (the Vertex rule),
where `tokens` is what the call requests, at most `max_output_tokens`; a request of 0 tokens
gets `max_output_tokens`. A direct call, including a direct OpenRouter call, reserves by this
rule. A hosted OpenRouter call (one that runs through the hosted broker) reserves 16 KiB plus
1,024 bytes per token, at most a third of 16 MiB. That is sized for a broker that counted the
whole stream with its per-event metadata. The broker counts the text, reasoning and tool
calls against the reservation, not the provider's framing around them, and ends a reply that
outgrows it as a reply at its length limit ([broker contract](model-broker-contract.md)).

A model broker from before this counted the whole stream. A reply there took 48 stream
bytes per token at the median, 99 at the 90th percentile and 121 at most, so the reservation
of a hosted OpenRouter call also holds a full reply beside such a broker, up to the third of
16 MiB. Hosted OpenRouter calls are admitted under `STUDIO_VERTEX_POLICY_JSON` when Vertex
uses the broker transport, and under `STUDIO_MODEL_INTERACTIVE_POLICY_JSON` otherwise.

### Reasoning level and output

A reasoning model counts its reasoning as output. With a 4,096-token allowance, a call
that reasoned at length ended with finish reason `length` before its answer or tool call,
and the turn failed on an empty reply. So the output a call asks for follows how much the
model reasons.

Settings > Models > Discovery has a Reasoning level, for a person or for the instance
(`provider_model_reasoning`; a person's own level wins where their own model choice
does). Discovery is Chief. A thread's delivery agent asks for `medium` and has no setting.
The levels on offer are the ones the selected model advertises in OpenRouter's model
index (`reasoning.supported_efforts`), and "Model default" names the index's
`default_effort`. A level is sent with a call only when the model advertises it; a level
saved for an earlier model is kept and not sent.

With each model selection (`model.selection`), Studio gives the agent the level to send
(`reasoningEffort`) and the output to ask for (`maxOutputTokens`), sized for the level in
effect: the one sent, else the model's own default, else `medium`.

| Level | Output tokens asked for |
| --- | --- |
| `none`, `minimal` | 8,192 |
| `low` | 12,288 |
| `medium` | 24,576 |
| `high`, `xhigh` | 49,152 |
| `max` | 64,000 |

Studio grants at most the policy's `max_output_tokens`, so a policy that allows 4,096
still ends long reasoning early. A reply that reaches its output limit in its text keeps
that text, and the agent adds one sentence that says so. An agent that receives neither field (an older Studio,
or the installation default, which is not a Settings choice) asks for 16,384
(`DEFAULT_OUTPUT_TOKENS` in `apps/agent/src/model_broker.rs`) and names no level.

### Coding budget class

A delivery sandbox's built-in coding session (coding harness `native`) runs inside the
agent, on the model of
[built-in coding](#connections). Studio sends `hostedCoding: true` in a thread's desired
environment only when the off-switch is not set and the installation is one of these:

- it has an installation model (Bedrock or OpenRouter) on the hosted transport;
- it has a brokered Vertex binding (`STUDIO_VERTEX_TRANSPORT=broker`);
- it has no hosted transport. The session then calls its model with the credential
  placed in the sandbox and reserves nothing in Studio.

Otherwise it is `false`, and the agent does not start the built-in coding session.
Studio sends the same value in a thread's activation, and the owner places it in the
boot, so a coding call that comes before the first provider refresh sees it.

The operator's off-switch is `STUDIO_HOSTED_CODING`. Absent, `1` or `true` is on; `0`
or `false` is off; any other value stays on and Studio logs a warning. Off, every thread
gets `hostedCoding: false` and Studio refuses `class: "coding"` (403) on every path,
the installation model included. A change applies at the next Studio start, and the
`providerRevision` raise below carries it into running sandboxes. It is a temporary
switch: remove it once the built-in coding session is proven on a hosted instance.
Release setup for release-test tenants sets it from the optional `vertex.hosted_coding`
boolean of its configuration (on when absent). A hosted instance gets its Studio
environment from the hosted blueprint, outside this repository. The owner carries the flag into a running sandbox only
on a provider refresh, so when the flag changes Studio raises each live thread
environment's `providerRevision` once (`team_delivery_environments.hosted_coding` holds
the value last sent).

The coding session's `budget.reserve` carries `"class": "coding"`. Without `class`, a
reservation is a conversation call, as before. Any other value is refused (403), and
so is `class: "coding"` in three cases: the off-switch is set; the conversation is
not a thread's delivery conversation (it has no `team_work` row); or the path is none of
the team's Default model, the installation's model (Bedrock or OpenRouter) and
brokered Vertex.

The agent reads its coding model from `model.selection` with `"job": "coding"`. The answer
repeats `job` and holds either `selection` (null: the installation's model) or `refusal`,
one or two sentences the thread shows. The reservation then carries `"codingModel": true`,
and Studio refuses it (403) when the choice has changed since; it never moves the call to
another model. An agent from before this names the installation's model without
`codingModel` and still gets it. A Studio from before this ignores `job` and does not
repeat it, so the agent keeps the installation's model (with no hosted transport, the
thread's model). A call through the team's own connection is paid by the team to the
provider. A call on the installation's model is paid through the installation's connection
and charged to the workspace where the broker charges for that provider.

A call that is interrupted after the provider may have
received it is sent again at most twice in a row and ten times in one turn, each time
with a new reservation, because it may be paid for twice.
Like every reservation, it is tied to the conversation's current harness session and the thread's
active binding, not to a running turn, so the coding process can reserve after the
supervising turn has ended. A coding call charges its own budget:

- its own window per thread conversation, a separate row
  (`model_interactive_budgets.class = 'coding'`). It opens and reopens like the
  conversation window. Coding calls never use the conversation window, and the
  supervising agent's calls never use the coding window;
- its own call count in the instance's current aggregate window
  (`model_call_permits.class = 'coding'`), apart from the conversation calls. The
  coding call limit is fixed on the aggregate row when the window opens
  (`coding_max_calls`).

Byte limits: each coding call keeps a per-call input and output limit, by default the
policy's `max_input_bytes` and `max_output_bytes`, under the 2 MiB per-call input
ceiling. A coding window holds the per-call limit times its calls, at most 64 MiB in
and 16 MiB out. The coding count of an aggregate window holds the per-call limit times
its coding calls, at most 1 GiB in and 256 MiB out. So a coding session is not held
to the conversation's or the instance's own byte totals: coding bytes are a separate
aggregate allowance on top of the conversation aggregate. These values are placeholders
pending a cost decision.

The built-in defaults apply when the policy has no `coding` block: 300 calls per
3600-second window per thread, 16384 output tokens per call, and 3000 coding calls per
aggregate window. They are placeholders pending a cost decision. An optional `coding`
object in the policy overrides any of them:

```json
"coding": {"max_calls": 300, "max_output_tokens": 16384, "duration_seconds": 3600,
  "max_input_bytes": 1048576, "max_output_bytes": 524288, "aggregate": {"max_calls": 3000}}
```

Each field is optional. Limits: 1–1000 calls, 1–64000 output tokens, 60–3600 seconds,
1 KiB–64 MiB per-call input, 1 KiB–16 MiB per-call output and 1–10000 aggregate calls.
Unknown fields are refused. The coding count has no window length of its own: it uses
the instance's aggregate window (`aggregate.window_seconds`). A policy without the
block stays valid. A used coding window answers `conversation_model_budget_used` and a used
coding count `instance_model_budget_used`, both retryable. No conversation call gets them.

A Studio from before this class ignores `class`, so the agent sends it only after it
sees `hostedCoding: true`.

To stop new built-in coding sessions without a rollback, set `STUDIO_HOSTED_CODING=0` and
restart Studio: threads get `hostedCoding: false` and coding reservations are refused.

Rolling Studio back to a release before this class:

- The earlier Studio counts coding permits in the instance aggregate. When the coding
  calls of the current aggregate window exceed its `max_calls`, every conversation gets
  `instance_model_budget_used` until that window ends, at most `window_seconds` later.
  Before the rollback, cancel the live built-in coding sessions, or wait out the window
  after it.
- The earlier Studio refuses a policy that holds a `coding` block (unknown fields fail
  start). Remove the block from `STUDIO_VERTEX_POLICY_JSON` before the rollback.
- The earlier Studio can read a thread's open coding window as that conversation's
  window until it ends.

The aggregate key is the trusted tenant plus a fixed UTC window, across every
organization and conversation. A transaction serializes
window admission; overlapping existing windows retain their immutable original
limits after configuration changes. Opening a conversation or organization never
resets the tenant's count. A conversation's count and its end are also immutable. They
count a conversation's calls and limit only coding ones.
Omitting every setting leaves standalone calls unmetered. Partial/invalid
hosted configuration fails startup; hosted admission never grants unmetered calls.

### What the provider checks do not catch

`apps/agent/src/model_broker/tests/provider_table.rs` has a row for every installation
provider, against fakes of Studio and the broker:

- Chat runs for Anthropic, OpenAI, OpenRouter, Tuara, Vertex and Bedrock. The table
  expects a refusal for ChatGPT, which the hosted transport does not carry.
- The built-in coding session runs for the installation's Vertex, Bedrock and OpenRouter
  models, and for a team's own OpenRouter, Tuara, OpenAI, Anthropic and compatible
  connections. ChatGPT is refused with a sentence that the member reads.

A new provider does not compile until it has its rows. The chat rows prove the transport of
each provider. They call a model that the test builds, so they do not prove how the agent
chooses and builds the chat model. The table also cannot show:

- a provider that behaves differently from its fake: event order, usage fields, error
  bodies, real rate limits, or reasoning that uses the whole output limit;
- whether the real Studio admits the provider for chat or coding, or whether the real
  broker accepts the request and reads its usage;
- a new model on a known provider with other limits, or without a price or credit rule;
- access, region rights, and network egress to the provider;
- a Studio, broker and agent of different releases.

So check a new provider or model live on a test tenant before you offer it:

1. Run one chat turn and one built-in coding session. Each must call a tool and use its
   result. For a provider without built-in coding, read the reason the member gets.
2. Ask for one long reasoning answer. It must not be cut.
3. Read the broker's `model_call` line of each call: `completed`, with token counts.
4. On an installation that uses credit, find the charge of each call.

## Connections

The user-facing connection manager is **Settings → Providers**, with personal
and instance-wide access through the
[Provider Library](../apps/studio/server/examples/THREAD_MINION.md#provider-connections).
Those connections store credentials and refresh material in OpenShell.

**Settings → Models** shows the effective provider, model ID, and source for each
row. **Discovery** sets the model of Chief's work in a project: its conversations
and its background work (Signals analysis, memory and vocabulary dreaming).
A thread's delivery agent runs on the Discovery model too: there is no Delivery
row, and a Delivery choice saved before it was removed is not read or shown (saving
one is refused). The delivery agent keeps its own fixed reasoning level. **Default**
(the role `system`) is what Discovery uses when it has no choice of its own or its
saved provider was since switched or revoked (or no longer offers its model), and
what a thread's work outside a thread environment uses. Built-in coding, which writes the code
in a thread when no Claude, Codex or Cursor subscription is connected, has no row: it uses
the instance's Default and the connection saved there, then the installation model. It
never uses the Discovery choice or a personal one. A Default that cannot write code (its
connection is gone, it is a ChatGPT sign-in, or the model calls no tools or reads fewer
than 64,000 tokens at once) stops the session with a sentence in the thread and is not
replaced by another model. With the hosted model
transport and no `STUDIO_PROVIDER_CREDENTIALS_CONFIG`, no row can be saved.
Personal role choices inherit the personal System default, then instance
role and System defaults, then the installation model. Instance choices inherit
only instance and installation defaults. The response includes the public
`installationDefault` identity configured by the operator.

`GET /api/v1/models/settings` retains visible personal and instance connections
even when the hosted transport cannot use them. Each model-compatible connection
includes `usable`; an unusable connection also includes `unusableReason` and
`unusableMessage`. Models and Providers use this server-owned eligibility rather
than inferring transport support from the provider library. Non-model providers
remain in the separate `unusable` list.

Hosted transport supports OpenRouter, Tuara, OpenAI, and Anthropic connections.
Other model-compatible libraries report
`provider_not_supported_on_hosted_transport`. A supported library without
`STUDIO_PROVIDER_CREDENTIALS_CONFIG` reports
`hosted_provider_transport_not_configured`, with its sentence from
[`model-refusals.json`](../apps/studio/web/src/model-refusals.json) (see
[What the person reads](#what-the-person-reads)). Standalone provider transport is unchanged.
Saving an unusable model choice is rejected before persistence. Both save and
runtime selection return HTTP 409 with the same stable reason code, explanatory
`error`, and `retryable: false`. This refusal does not change conversation recovery
or lifecycle behavior.

A creator-owned personal Chief conversation can use its owner's personal model
choice. Shared, isolated, and external conversations use instance defaults. A
selected hosted provider uses the existing finite reservation and one-use permit.
For those calls, `STUDIO_PROVIDER_CREDENTIALS_CONFIG` points Studio at the existing
private credential-relay configuration. Studio exports only the authorized
connection's required API key through the operator-authenticated relay. Export
has a three-second bound and occurs before claiming the lease. Studio rechecks
current selection and resource authority after export and under the claim lock.
The key is returned only on the authenticated host claim response and is never
included in a native reservation, stored in the permit ledger, or sent to a guest.

The Provider Library is scoped by `STUDIO_SANDBOX_ACCESS_TENANT`. Hosted permits
and broker callbacks use `STUDIO_MODEL_TENANT_ID`, or the `tenant_id` in
`STUDIO_VERTEX_BINDING_JSON` for native Vertex-backed admission. The trusted Studio
configuration binds both scopes. Reservation and claim validation use the broker
admission scope, and selection and credential lookup use the Provider Library scope.

The `/api/v1/organizations/{org}/model-connections` endpoints remain the retained
hosted admission interface for operator-managed model bindings. They are not a
second Settings tab. An organization administrator can request a customer API
admission record, select an active binding per provider, or revoke one. Creating
a record stores only a label/provider and returns its setup reference; it cannot
activate an identity or accept cloud/provider account IDs as authority. An
OpenShell connection does not itself attest hosted exchange or inference.

`authorized_by` is the person who authorized a connection, when a person did: the
administrator who created or selected it. A platform-owned connection is
authorized by the installation's operator, who configured or enrolled it, so its
use never depends on a person: the connection Studio adds from a Vertex binding
records none, and a recorded administrator who is later demoted does not stop it.
A customer-owned connection spends the organization's own provider account, so it
is usable only while its recorded administrator still administers the
organization, and never without one.

These rules hold in every profile, self-hosted included:

- **Rows added at the first call.** With a Vertex binding, the connection Studio
  adds at an organization's first model call has the derived version 5 id and no
  `authorized_by`. It is added even when the organization has no administrator.
- **Platform rows.** Use never rechecks a recorded administrator, whether Studio
  added the row, an operator enrolled it or an administrator created or selected
  it. Customer rows still require their recorded administrator, and a refused use
  logs `check="connection has no authorizer"` when none is recorded.
- **New ids.** The create route refuses an `operationId` that is not a random
  (version 4) UUID with HTTP 400: "The operation ID must be a random (version 4)
  UUID. Generate a new one and send the request again." Enroll refuses a new
  connection whose id is not version 4. Existing rows of any version keep working
  for listing, selection, revocation, reservation, an exact enroll replay and the
  self-hosted broker sync.
- **The enroll route in the brokered Vertex mode.** It answers with the Vertex
  broker authority. With `platform_connection: "derived"` it refuses any Vertex
  enrollment; other providers are unaffected.
- **An occupied derived id.** If another row holds the derived id or the
  organization's selected Vertex connection, Studio logs one error line and
  refuses with HTTP 409 and code `platform_connection_not_added` (see
  [What the person reads](#what-the-person-reads)).

A separate broker-authenticated `POST /internal/models/connections/enroll`
attests a broker-owned verified connection binding:

```json
{"tenant_id":"<placement>","organization_id":"<uuid>","connection_id":"<uuid>","connection_revision":1,"provider":"openai.responses","ownership":"customer","enrollment_id":"<broker-owned reference>","google_subject":"<numeric Google subject>","exchange_verified_at":"<RFC3339>","inference_verified_at":"<RFC3339>"}
```

The broker/operator must actually verify exchange and inference first. The route
requires independent broker authority, recent verification timestamps and the
existing admin-created customer record. It trusts that authority's attestation;
local fixtures do not verify a real provider. In the `STUDIO_MODEL_*` mode a
platform alias can be enrolled by that operator authority directly and then
selected by an administrator; until a Vertex connection is enrolled, a hosted
reserve for it is refused with HTTP 409, code `hosted_model_not_enrolled` and
`retryable: false`. An installation with a Vertex binding adds its platform
connection itself and does not enroll it. An exact
authenticated replay of an active enrollment returns its current connection
without changing selection, authorization, revision or timestamps, even when its
stored verification is older than 24 hours. Timestamp identity is evaluated at
the stored microsecond precision. Changed identity or proof requires a
new connection; revoked connections cannot reactivate. Fresh verification is
required for every new activation.
Customer subjects cannot be reused by another organization or platform billing,
including historical revoked records. Customer billing requires a dedicated
provisioner-enrolled tenant Google identity; a shared platform Google identity is
insufficient. The broker independently resolves the exact connection UUID/revision
to its operator-owned target. Browser/runtime requests cannot supply that target.

## What the person reads

Studio answers each model refusal a person can act on with HTTP 409, a stable
`code`, `retryable` and one sentence as its `error`. The sentences are in
[`apps/studio/web/src/model-refusals.json`](../apps/studio/web/src/model-refusals.json)
(`sentences`, by code); Studio's table (`ModelRefusal` in
`apps/studio/server/crates/studio-core/src/error.rs`) and its tests keep that file
equal to what Studio sends.

Who can act, in the table and in every sentence, is named with the ontology's phrase
for the operator, "the people who run this Supabuild installation"
(`apps/studio/server/src/system_mcp/ontology.md`), with the product named as the web
app shows it: "the people who run this Studio installation". No sentence sends a member to an
organization administrator: no screen, CLI command or MCP route lets one act on
these states (the only route is the hand-written
`/api/v1/organizations/<org>/model-connections` API).

| Code | State that produces it | Who can act |
|---|---|---|
| `hosted_model_not_enrolled` | The provider's connection must be enrolled first | The people who run the installation |
| `provider_not_supported_on_hosted_transport` | The hosted transport does not serve the selected provider | Whoever chooses the model: choose another provider |
| `hosted_provider_transport_not_configured` | No `STUDIO_PROVIDER_CREDENTIALS_CONFIG` for a supported provider | The people who run the installation |
| `hosted_model_not_turned_on` | The organization has no active selected connection for the provider (also a customer connection still pending enrollment) | The people who run the installation |
| `platform_connection_not_added` | With `platform_connection: "derived"`: Studio can't add or use the organization's derived Vertex connection, or another Vertex connection is selected beside it | The people who run the installation |
| `conversation_model_budget_used` | A thread's built-in coding window has no call, input or output left. Never a conversation call | Nobody: a later try works |
| `instance_model_budget_used` | The instance's coding count has no call, input or output left. Never a conversation call | Nobody, unless it keeps happening: the people who run the installation set the window |
| `model_request_too_large` | One call's input can never be admitted: above the policy's input limit or the per-call ceiling of 2 MiB | The person: start a new conversation |

Hosted and direct provider calls answer with the same codes. `retryable` is `true` exactly
for the two used coding windows: the same call can succeed later without anyone changing
anything. Both lengths are configurable (`duration_seconds` and `window_seconds`, 60 to 3600
seconds). Nothing retries on them automatically: the Agent never retries a typed refusal
within the call.

A model call's input is the system text, the tools, the conversation's history,
the results of the tools the turn has called so far, and any files of the message
being sent. A message's text is at most 32,000 bytes and earlier files are sent as
their names. Files reach a model only from a message to Chief inside a thread;
Chief's own conversation, a Discovery ask and the delivery agent take text only.
The too-large sentence tells the person to start a new conversation (Chief's "New
conversation" action); in a thread an authorized teammate's retry starts a new session.

The Agent passes on exactly these codes, on `budget.policy` and `budget.reserve`,
from both of its routes to Studio: the host runtime's broker route and a sandboxed
runtime's conversation operations route. Its failed turn carries the code as
`details.personFacingReason`. The web app shows that code's sentence in the
failed-turn row after the last message, in Chief's conversation and in a thread
alike. A thread's row comes from the live stream only: reloading the thread does
not rebuild it from history, and the thread's stored failure text (below) is what
stays. Studio's tests check that the map holds exactly Studio's table, and the
Agent's tests that its codes (`ADMISSION_REASONS` and `AGENT_REASONS`) are exactly the map's.

Several codes in the table are the Agent's own and Studio never answers with them.
`outside_agent_not_allowed` and `outside_agent_check_failed` are about a message of an outside
agent: Studio did not admit its connection, or gave the Agent no answer about it. That turn
fails before any model call or tool, the conversation stays open, and the next message asks
Studio again. The Agent sends both as their sentence in the failed turn's `message`.

`thread_has_no_model` is Studio's answer to `model.selection`, not to a model call, on an
installation without the hosted transport and without an installation model. There a thread's
sandbox holds one key per provider, and the starter's own key takes the place of the team's. The
team's chosen model stays when both keys are for the same provider; the person's key pays. When no
chosen model fits a key the sandbox holds, the thread runs on the Agent's packaged model. Studio
refuses it only when that model certainly has no key. An installation can give its sandboxes a key
of its own (the owner's `--model-provider`), which Studio does not know, so the Agent says in
`packagedKeyMissing` whether it has none. A connection from Settings in the same place replaces
that key, and then the connection decides. Without the field, from an older Agent, nothing is
refused. The Agent sends this refusal as its sentence too. The sentence names two pages by their
Settings path: the person's own connections, and the team's models, which only an administrator
can change. The thread, Chief, the cards and Slack draw both as links, and a connected agent gets
them in `attention.waitingFor.settings`.

When a hosted call is still rate limited after the Agent's wait (`apps/agent/src/model_rate_limit.rs`:
up to 120 seconds, following the provider's `Retry-After` or `X-RateLimit-Reset`, which the
model broker passes on as `retryAfterMs`), the failed turn carries
`team_model_busy` (the provider limited it), `team_model_calls_full` (the
team's share of the broker was full) or `installation_credit_held` (calls that still ran held the
rest of the credit; it needs `agent-harness` level 11, and a broker below level 8 sends no class for
it, so the Agent reads a full share). A long-lasting provider class (`credit`, `key`,
`model_not_found`) fails at once as `team_model_out_of_credit`, `team_model_key_invalid` or
`team_model_not_offered`. On a person's own provider connection the same classes fail as
`personal_model_out_of_credit`, `personal_model_key_invalid` or `personal_model_not_offered`,
and a model the person's own default chose on a team connection also fails as
`personal_model_not_offered`; Studio's reservation says which (`personalConnection`,
`personalModel`). A personal failure never sends an admin a message. A brief class is
retried, then fails as `team_model_provider_problems` or `team_model_unreachable`. The
broker's own billing 402 fails as `installation_model_billing`, and its 403 of class
`billing_ended` as `installation_billing_ended`, which needs `agent-harness` level 10. An old broker sends no
class, so the Agent keeps today's retry and the reader shows the generic sentence. The
harness neither retries nor reissues a typed refusal. Before `agent-harness` level 7 a call
still rate limited after the wait failed as `model_call_not_started`, which every reader
showed as "Hamster could not start the model call … ask the people who run this
installation". The `team_model_*` and `personal_model_*` codes other than
`team_model_calls_full` need level 9. A Studio that does not know a code reads it as
`model_access_refused` ("Hamster did not permit the model call. Check the model access and
its allowance, then send a message to continue.").

A reader that has the turn's events names the model in the rate-limit sentence: the
`modelId` of the turn's last `step.started`. It shows the display name Settings shows for that
model, without the provider's part ("Claude Sonnet 4.6" for
`bedrock/us.anthropic.claude-sonnet-4-6`), and the model id without its outer router only when
no catalog names it; one that has only the failed event says "the selected model". The web app
asks `GET /api/v1/models/rate-limit-hint?model=<reference>&conversation=<id>` for the name and
the link. Every surface links "choose another model in Settings" to the model choice the person
can change:
the instance's Inference page for an installation administrator, their own for anyone else.
The web app draws it as a link, a Discovery ask's error carries it absolute as
`failure.settings` (`{"label","url"}`) for an agent to pass on, and a Slack ask's reply draws
it as a Slack link. This failure comes only from the hosted model broker, where a member's own
model choice serves their Chief conversations, their asks (Slack asks included) and their
thread deliveries, so the personal link always reaches the model that failed. A full team
share names no Settings step, because another model shares the same limit.

A conversation that does not fit in the model's context (`conversation_too_long`,
`model_context_too_small`) links "choose a model with a larger context in Settings" in the same
three places. It can come from any connection. Where a member's own choice does not serve the
conversation (an installation without the hosted broker, or isolated work), only an
administrator can change the model: the sentence then says "ask an administrator" and has no
link (`askAdministrator` in the hint). `apps/studio/web/src/turn-failures.json` holds both
wordings. The agent's own sentence names no page, because it does not know Studio's address.

A model server that refuses the key of a call fails the turn as `model_configuration_invalid` or
`model_call_rejected`, by the shape of its answer. Studio reads a 401 as a refused key, and a 403
only when the answer names the key; any other 403 keeps the text of its code. The agent's events
do not name the connection. Without the hosted broker a sandbox holds one key for each provider,
so Studio finds the connection when it shows the failure, never when a message is sent. The text
then names the connection and the Settings page: "Replace the key in …" for a person who can, "An
admin can replace the key in …" for anyone else and in a thread's status line, which every member
reads. A member's own connection is named only to that member. A key of the installation itself is
on no Settings page and keeps the text of its code. The web app sends `&refused=<provider>&at=<time>`
to the hint and gets `refusedKey` (`{"reason","next"}`); a Discovery ask, its Slack reply and the
status line ask on the server (`provider_models/refused_key.rs`). `refusedKey` in
`turn-failures.json` holds the wordings. With the broker, its own reasons
(`team_model_key_invalid`, `personal_model_key_invalid`) apply.

| Code | State that produces it | Who can act |
|---|---|---|
| `model_provider_rate_limited` | An earlier Agent still sent this after a provider rate limit | Nobody: a later message works, or the person chooses another model |
| `team_model_calls_full` | The team's share of the model broker is still full after the Agent waited | Nobody: a later message works |
| `installation_credit_held` | Calls that still run hold the rest of the organization's credit after the Agent waited | Nobody: a later message works |
| `team_model_busy` | The model is still rate limited after the Agent waited | Nobody: a later message works |
| `team_model_out_of_credit` | The team's model account is out of credit | An instance admin: restore credit on the team's model |
| `team_model_key_invalid` | The team's model key no longer works | An instance admin: replace the key |
| `team_model_provider_problems` | The model provider is having problems after retries | Nobody: a later message works |
| `team_model_not_offered` | The team's chosen model is no longer offered | An instance admin: choose another model |
| `team_model_unreachable` | The Agent cannot reach the model after retries | Nobody: a later message works |
| `installation_model_billing` | This installation's model billing refused the call | An instance admin: check installation billing |
| `installation_billing_ended` | Billing has ended for this instance while it still runs, so the broker refused the call | An instance admin: suspend and resume the instance in the Dashboard, which starts billing again. The admin gets a link to the instance's page there; anyone else is told to ask an organization admin |
| `personal_model_out_of_credit` | The person's own provider is out of credit | That person: restore credit, or change their provider in their Inference settings |
| `personal_model_key_invalid` | The key of the person's own provider no longer works | That person: replace it in their Inference settings |
| `personal_model_not_offered` | The model the person's own settings chose is no longer offered | That person: choose another in their Inference settings |

Nothing else reaches the person as written:

- A refusal without one of these codes, or a 400, 401, 403, 404 or other 4xx, ends
  the Agent's model call with its own sentence (`RESERVATION_FAILED` in
  `apps/agent/src/budgets.rs`), on the brokered and the native path alike
  (`budgets::studio_error`). Studio's text stays in the Agent's warning log.
- A 502, 503 or 504 on `budget.reserve`, with a JSON, HTML or empty body, and a
  connection that was never made, are waited out on the brokered path within the
  model call's one wait of up to 45 seconds, which also covers the broker's own
  503; after it the call ends with `RESERVATION_UNAVAILABLE`. The native path does
  not wait them out: they end the call with `RESERVATION_FAILED`.
- The web app never shows any other text of a failed turn. Without a known reason,
  Chief's conversation and a thread show their fixed lines.
- A thread's failure text (its `progress`, shown in the thread, the
  thread card, `read threads/<id>`, `team.get` and subscriber events) is
  "Delivery execution failed: " and the refusal's sentence, or "Delivery execution
  failed." otherwise. A Discovery ask to Chief that fails (`read
  discovery/<invocationId>`, the capture card) reports the refusal's sentence, or
  "Chief's turn failed.". In both, a failed model call whose message is exactly
  `credential_unavailable` (the agent's environment refused the call because the
  model credential it holds expired) reads as Studio's sentence for it
  (`ModelRefusal::MODEL_ACCESS_UNAVAILABLE`). A thread that failed before Studio
  typed model refusals stored the agent's message after that prefix; migration 0146
  keeps it only when it is exactly one of Studio's sentences and otherwise stores
  the fixed line, also where stopping the thread copied it after "Last progress: ".

### Mixed versions

Studio and the Agent release separately (`contracts/interfaces.json`):
`studio-agent-api` level 3 is Studio sending these codes, and `agent-harness`
level 2 is the Agent setting `personFacingReason` for them. Neither consumer's
`speaks` rises, so either side may run beside an earlier one, and each reads the
other's earlier form:

- An earlier Agent passes Studio's sentence on as the failed turn's `message`. Studio
  and the web app show a `message` only when it is, character for character, one of
  Studio's sentences: today's, or one an earlier Studio sent without a code
  (`earlierSentences` in the map). Any other `message` is never shown. An earlier
  sentence reaches the new web app only from history stored before the deploy, since
  a new Studio sends only today's. This is narrower than before, not closed: a
  provider whose error is exactly one of these sentences would be shown, as Studio's
  sentence.
- With an earlier Studio, which sends some refusals without a code, the Agent passes
  an uncoded 409 on as written only when its text is exactly one of those earlier
  sentences (`EARLIER_STUDIO_SENTENCES`), as it did before; any other uncoded text
  reads as `RESERVATION_FAILED`.

Release order: none is needed for these levels. The transitional readings go when
the contract raises `agent-harness` `min` to 2 and `studio-agent-api` `min` to 3,
each one release after every consumer speaks the new level.

To add a refusal: add a row to Studio's `model_refusals!` table, its code to the
Agent's `ADMISSION_REASONS`, its sentence to the map, and its row to the table above.

## Calls and recovery

The native signed `budget.reserve` capability with `hostedBroker:true` obtains a
finite reservation and a random one-use call permit. PostgreSQL stores only its
SHA256. The permit binds tenant, organization, actor, conversation, session,
call, provider/model, selected connection revision, limits and deadline. Its unclaimed lifetime is at most 110 seconds and at least 60 seconds from its own issue: a retry takes over the expiry of the reservation it replaces only when more than 60 seconds of it are left (see above).

Broker-only `POST /internal/models/claim` consumes it atomically, binds the actual
provider wire SHA256 and wire byte count and returns a unique lease. The native
abstract request digest remains a separate audit field; it is never compared to
provider JSON. Concurrent/replayed claims cannot grant another send, including
when the first response is lost. Live Casbin, external-grant, conversation
and connection selection are checked at claim and through
`/internal/models/authorize`. The broker must recheck at least every 30 seconds and
stop on any denial, timeout or authorization outage.

Studio gives a claim 4 seconds, less than the broker's 5-second wait for it. If the
credential export or a budget row is not ready by then, Studio answers 503, takes no
lease and leaves the permit unclaimed, and the caller reserves again. A lease is
committed only for a claim that finished in time. Studio writes one warning for a claim
it gives up (`hosted model claim not taken in time`) or refuses
(`hosted model claim refused`), each with the step or the check that stopped it. A
native call claims in its own reservation request and has no such limit. A reservation
and a claim read the model selection through their own transaction's connection, so
they hold the organization row and the budget rows without waiting for another
connection of the pool.

Only the bound broker lease may call `/internal/models/complete`. A completed
receipt requires both valid provider token counters and a bounded byte count.
The byte count is what the model wrote (text, reasoning and tool calls), and at least 1
once the provider sent anything. A broker from before this reports the whole stream's
bytes, which charges more.
A completed receipt charges its measured output bytes, and so does a brokered call's
failed receipt. A brokered call's failed receipt with no output byte counts nothing:
no call, no input and no output. The broker sends one only when no provider body byte
reached it: the send never left the broker, or the provider answered with an error
status. Counting the second case as nothing assumes that a provider does not bill a
request it answered with an error status. So the count does not include requests the
provider refused. What bounds them is the broker, per tenant: 1,000 admitted attempts a
minute and 50 calls at once (`docs/model-broker-contract.md`, "Hard pilot
maxima"), held in the broker's memory, so they start again when the broker restarts.
A native call's failed receipt keeps the
complete reservation until the call's deadline: on the native path the agent reports
its own usage, and a report that breaks a limit is settled failed whatever byte count
it names. A missing receipt, a cancellation or an unknown send also keeps the complete
reservation until the call's deadline; after it, a brokered call's receipt charges the
output bytes the broker measured, and a native call counts no output.
Completion is idempotent for the exact receipt and may
record usage after revocation. It creates no new resource access. Existing native
`budget.settle` cannot settle/refund hosted broker calls.

Hosted `strict_tokens` is rejected until an authorized provider counting flow
exists.

Migration 0032 is additive. A rollout must deploy the migration before enabling
native broker mode, separately inject Studio-only authority and native ingress,
enroll/verify/select the provider binding, and qualify the exact broker/System
artifacts. Removing hosted configuration is not an authorization rollback for
already-paid or unknown calls; preserve the ledger. Do not claim provider login,
consumer OAuth support, real inference or live billing qualification from these
unit, HTTP/database or isolated browser fixtures.
