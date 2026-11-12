# Collaboration eval evidence

## 9 November 2026 — first direct-MCP decision slice

Scenario: [decisions.py](decisions.py), assertions from COL-01/03/05 in the
[contract](../../docs/collaboration-eval-contracts.md).

| Candidate | Observed result |
| --- | --- |
| `68c54c49` (runtime source based on `c113cbcf`) | FAIL: replay changed `reviewedRevision`; replay of rejection that retired accepted guidance returned `reject` instead of the committed `retire`. Other assertions passed. |
| `f347c826` | PASS: all 18 assertions through real local OAuth and `/mcp`. The stack was stopped, checked out at this revision, rebuilt and restarted before the run. |

The fix reads the action and reviewed revision from the persisted acceptance
receipt instead of constructing them from the retry request. The scenario was
unchanged between the failing and passing runs. Each run's synthetic scope ended
retired; local fixture IDs and logs are kept outside Git.

The branch was then rebased onto `57f3346f`, producing fix commit `40965053`.
The intervening runtime changes affect only provider-admission reporting in
`providers/mutations.rs` and its tests; receipt code and this eval are unchanged.
The direct-MCP evidence above is reused for that unchanged behavior, not relabeled
as a run on the later commit.

Validation also includes Studio Rust formatting, scenario Python syntax, relative
document links and whitespace checks. A focused existing database regression is
extended to assert original receipt fields and the adapted retirement action.
It passed on `f347c826`: `postgres_a_person_decides_through_their_agent`, one
isolated-schema test, zero failures. The initial SDK issue was resolved for this
run by selecting the installed macOS 26.5 SDK.

## Limits and remaining work

This is a local development qualification of these assertions only. It is not
production deployment, Foundry build evidence, full COL-01/03/05 coverage, or
qualification of Grok, Claude or ChatGPT UI. No model turns or feature delivery
were requested by the scenario. Hosted clients, webhook flows, aggregate reads,
the other contract slices remain NOT RUN unless recorded below.

The initial stack reported expired Vertex application-default authorization
(`oauth_invalid_grant` / `invalid_rapt`). The operator refreshed it on 9 November;
the new owned stack is running. Model scenario evidence is recorded separately
from the direct MCP results below.

The first focused regression build encountered a macOS 27.0 SDK/local-linker
incompatibility (`arm64e.x1` in SDK stubs). The retry selects the installed macOS
26.5 SDK for that command only; no global toolchain settings were changed.

## Scenario checklist

**36 of 36 scenarios passed: COL-01–36.** Partial proof is identified explicitly;
remaining requirements retain their original contract.

| Scenario | Status | Evidence / next proof |
| --- | --- | --- |
| COL-01 | PASS | Real fresh Codex and Claude clients recovered the same accepted/proposed/historical facts with citations and revisions; read-only traces, no new work and outsider refusal verified below. |
| COL-02 | PASS | Real Discovery plan cites accepted Postgres and wishlist-sync, separates the conflicting proposal and reports gaps; read-only tool receipts verified. Existing completed deliver-now variant reused with its explicit merge assumption and unanswered retention question. |
| COL-03 | PASS | Reviewable direct proposal, provenance, exact/changed retries and named-decider permission boundary verified below. |
| COL-04 | PASS | Direct grouped reads, question resolution, pagination, scope and no-model-turn checks; real native model overview including the pending teammate question; recipient freshness verified below. |
| COL-05 | PASS | Authorized person, full attributed receipt, exact retry and no duplicate acceptance/publication verified below. |
| COL-06 | PASS | Real changed-content review, atomic stale refusal, explicit fresh acceptance, retries and two-member races verified. |
| COL-07 | PASS | Real Discovery/model question, same-ask continuation and duplicate-answer recovery; stored resolution and no unintended work verified below. |
| COL-08 | PASS | Real two-recipient privacy, cross-answer refusal, attributed answers, original-owner continuation and access closure pass. New delivery-now run starts before approval and continues coding with both questions open; Discovery then steers the same thread after the answers. |
| COL-09 | PASS | Original missing-alert question remains open with actionable fallback; real ambiguous-name and controlled-expiry cases make no route or invented answer. Nonmember evidence and completed deliver-now work with a recorded missing-alert route are reused explicitly. |
| COL-10 | PASS | Two real Delivery questions, three signed client callbacks with respondent-only actions, wrong-respondent refusal, answer replay/race, and unrelated-question preservation passed. Same thread continued with Codex and committed code using both answers. |
| COL-11 | PASS | Both local webhook modes and lifecycle checks passed; actual Codex and Claude CLI polling runs deny unconfigured monitoring and preserve uncertainty about unavailable questions. |
| COL-12 | PASS | Four-actor live recipient matrix, outcomes, withdrawal privacy, backlog/recovery and actual Claude CLI text-first/explicit-card tool behavior verified. No hosted UI rendering qualification claimed. |
| COL-13 | PASS | Signed callback retries retain identity/payload, forged/tampered callbacks are refused, and actual Claude CLI duplicate/delayed/hostile/payloadless runs read current state without mutations. |
| COL-14 | PASS | Approval, project read, Source and connection revocations refuse/redact stale access; real routed-question attempts fail after revocation, other members continue, and original receipts remain attributed. |
| COL-15 | PASS | Actual wishlist/Postgres delivery and changed-baseline CSV delivery both completed with published Source and passing implementation checks; original baseline, adopted changes and remaining judgment stay visible. |
| COL-16 | PASS | Existing deliver-now implementation completed with unresolved input; paired explicit wait preserved Ben’s pending decision and started no implementation. Corrected outreach explanation and read-only continuation verified below. |
| COL-17 | PASS | Direct MCP steering/replay and Discovery automatic same-thread steering both produced published, validated implementations. Material cost/isolation expansion was surfaced for owner judgment with only read-only tools; authorized delivery was preserved. |
| COL-18 | PASS | Automatic same-thread adoption produced attributed reference knowledge, reconciled old assumptions and removed pending standing from both answered choices. Peer reads, feature context and search expose the current facts with no fabricated acceptance receipts; prior exact-publication replay evidence is reused. |
| COL-19 | PASS | All four variants pass: stronger guidance, surfaced architectural shift, explicit new standard, and a reasoned local exception steering the existing delivery while preserving the general rule. |
| COL-20 | PASS | Real client maps displayed b to stable ID, accepts as Ana despite awaited Ben, refreshes groups and recovers exact receipt; existing stale-revision tests reused |
| COL-21 | PASS | Awaited teammate without decision authority receives an attributed outcome and concern invitation; delivery implements the accepted choice without waiting for acknowledgement. Text-only and compatible MCP UI payloads retain references. |
| COL-22 | PASS | Attributed concern recording and exact retry have no hidden work effect; explicit native steering assessed the claim against the existing implementation and completed with relevant validation. |
| COL-23 | PASS | Real Discovery and Delivery cases pass. Delivery surfaced nonblocking empty-state judgment, implemented and documented routine choices, and completed with nine checks before an answer. A second real Delivery question appears in the direct outstanding read while coding proceeds. Explicit-wait evidence is reused. |
| COL-24 | PASS | Open-after-completion evidence is preserved. Matching late answer records attribution and shared knowledge without another bound delivery; changed answer preserves prior merge evidence and completes one linked replacement follow-up with eight PostgreSQL checks. |
| COL-25 | PASS | Original Discovery automatically created the replacement follow-up, linking scope, decision/receipt and prior delivery. Recovery retained the same identity; replacement implementation passes eight PostgreSQL checks. Original late-answer replay creates no additional work. |
| COL-26 | PASS | Two-client races and receipt retries preserve the first answer; an informed override preserves both revisions, steers the same delivery once and produces a validated implementation. |
| COL-27 | PASS | Approval requested privately, no contact before approval, refusal respected, approved contact scoped, explicit ask avoids repeated approval. New delivery-now run starts before outreach approval and remains running while both teammate questions are unanswered. |
| COL-28 | PASS | Current-workspace real MCP/Discovery run verifies same-issue follow-up, new-person and expanded-topic approval/refusal, attributed answers and privacy. Earlier explicit-approval-origin evidence reused. The separately retained transfer-blocked attempt is not recovery-qualified. |
| COL-29 | PASS | Real Discovery uses sourced shared facts without outreach; synthetic automatic-context and human-confirming clients both answer through real MCP without fabricated policy approval. |
| COL-30 | PASS | Shared-question fanout, concurrent/reversed answers, outcomes, retries, disconnect/readback and per-connection revocation verified |
| COL-31 | PASS | Single direct/native feature context; in-progress, completed/open-choice, supersession, fresh-client explanations, references, privacy and missing-evidence interpretation verified |
| COL-32 | PASS | Status-only real-client read remains mutation-free. Explicit continuation and native retry preserve the existing follow-up identity and now produce a completed replacement implementation with real PostgreSQL validation. |
| COL-33 | PASS | Fresh signed stopped callback has correct wording and read-only references; active question withdrawal, late reply and duplicate-stop checks pass. Earlier decision withdrawal, shared-choice preservation and context evidence are reused. |
| COL-34 | PASS | Reassessment preserves settled format and obsolete email as reference knowledge, retains only the relevant filename choice, and completes linked resumed delivery with eight PostgreSQL checks. Fresh approval precedes successful scoped contact; old withdrawn replies are refused without restarting either thread. |
| COL-35 | PASS | Real Chief started delivery from an accepted decision in 4 model calls and 89,552 input tokens, reading the knowledge context first and no code. A request written in prose, which had taken 29 calls, 1,395,240 tokens and 38 code lookups on Foundry, was handed over in 4 calls and 65,442 tokens with none. A code question was answered in 4 calls from two searches and two partial reads. The eval repository is small, the in-turn lookup note did not fire live, and delivery itself did not run. |
| COL-36 | PASS | Across a workspace generation change 17 asks got no 403: 10 completed and 7 were told to retry; a same-key retry completed once. A connection without access still got 403. Through a restart the owner made at most 36 lifecycle calls a minute and 4 in steady state, and about 40 with a provider that never installs, with none refused; readiness took about 3 s as before. The still-starting 401 needed a fault injection, and Foundry itself is not measured. |

## 9 November 2026 — reviewed revisions and concurrent answers

Serving revision: `6d033c38`, built and launched in owned slot 6, with the custom
state directory retained for subsequent scenarios. Canonical main was fetched and
the branch rebased onto `6a6cf573` before this implementation. No merge is claimed.

- `decisions.py`: **PASS, 21 assertions**, real OAuth and MCP. Adds rejection of
  stale competing decisions, rejection before the historical no-op path, and a
  conflict containing the current decision, receipts and a read reference.
- Scratch two-member race: **PASS, 19 assertions**, real OAuth and MCP in the
  shared synthetic project. Two concurrent accept/reject calls at one revision
  commit exactly one answer. The other client sees the current decision and
  explicitly revises it. Retries recover both the first and revised receipt.
  The second round swaps the member/action pairing. Fixtures finish retired;
  temporary project approval grants are created and removed via Studio's normal
  administrator API, not direct database changes.
- Existing MCP routing checks: **PASS, 23 tests**.
- Existing `postgres_a_person_decides_through_their_agent`: **PASS, 1 test**,
  including stale rejection and structured current context.
- Existing event payload unit check: **PASS, 1 test**. The webhook database check
  initially failed because its exact field list did not yet include the new
  `revision`; its assertion is corrected in `15a31fc5`: **PASS, 1 database test**.
  This is a test-only change; the serving runtime remains `6d033c38`.

The race setup initially selected the founder's private control project; teammate
OAuth consent correctly returned forbidden. It then uses the shared project.
The first scratch race also reused a fixture key across rounds; publication
correctly refused that changed operation. The script now uses separate keys for
each round; no product behavior was weakened.

The new decision path requires the reviewed `revision`, and serializes freshness
checking, receipt lookup and mutation with publications. Webhook action links bind
the same revision. A stale answer returns a structured conflict and the current
readable context; it never automatically retries against unseen state.

These results do not qualify arbitrary choice answers, delivery steering,
changed-content review, hosted client UIs, or the full COL-26 journey. Those remain
open on the checklist. The stack remains available for subsequent agent evals.

## COL-07 — PASS: initiating-person question and continuation

**Runtime:** `6d033c38`, owned slot 6, real OAuth `/mcp`, Studio, Discovery, Adam,
OpenShell and the configured Vertex model. The refreshed application-default login
worked. These are model-backed observations, not a scripted agent response.

Discovery was asked to plan saved carts, clarify merge versus replace, and wait
before proceeding. It produced one durable input request with merge, replace and
shopper-choice options plus freeform input. A separate MCP read recovered the same
request. The initiating member answered replace; the same invocation completed
and explained replacement instead of combining carts. The request was no longer
outstanding. Repeating the exact answer succeeded and preserved the completed
result without starting a new ask.

The two scratch MCP runs passed 9 assertions in total. Read-only inspection of
persisted runtime evidence found one resolved input with the member's exact answer,
matching respondent/replier identity and one reply operation; the conversation
transcript contains exactly one `input.requested` and one `input.resolved` event.
There were zero knowledge publications after the ask began and zero delivery work
records in its synthetic project. No shared acceptance was invented.

The model's final explanation included an unnecessary distinction between an
external-agent conversation and approval in Studio. The requested exercise
explicitly prohibited shared-guidance changes, and it complied. This wording is
not evidence for the adopted-knowledge contract; verify and correct that behavior
under COL-18 rather than treating this run as its qualification.

Private scratch scripts, sanitized eval output, input/result identities and stored
proof are retained with this task's local evidence artifacts. No credentials or
conversation transcripts are committed. Hosted clients' own reasoning/UI remain
outside this local qualification.

## COL-03 and COL-05 — PASS: reviewable proposal and attributed acceptance

On serving revision `6d033c38`, the scratch proposal scenario used two real OAuth
MCP connections in the shared local project. The direct-publication variant of
COL-03 returned a stable document ID, revision and Studio URL. Readback retained
the problem, alternatives, recommendation, rationale, applicable feature, evidence
reference and named decider, and identified the actual proposer. Exact retry
returned the original document/revision; changed content under the same key was
refused. The named teammate initially had no approval permission: their attempted
acceptance was forbidden. Being named did not grant authority.

For COL-05, the fixture owner granted that teammate temporary project approval
through the normal admin API. The teammate read and explicitly accepted the
proposal. Readback showed accepted standing and one receipt containing the
teammate's name, exact reason, time, `mcp-app` channel and reviewed/result revisions.
Retry recovered the original receipt, with no additional receipt or publication.
The temporary grant was removed and the synthetic document retired. This path
records knowledge acceptance only; no Source approval or release was requested.

The scratch scenario passed 14 assertions. This qualifies the direct MCP variants;
it does not imply hosted client UI coverage. Scripts and raw synthetic evidence
remain in the task's private local evidence directory.

## COL-06 — PASS: changed-content review

Serving revision `6d033c38`, same owned stack and real OAuth/MCP/Discovery/model
path. A client read proposal A recommending wishlist-sync. Discovery then edited
that same document into proposal B recommending a separate cart synchronization
service, with the guest-cart rationale, preserving its identity and proposed
standing. The saved A/B contents show a material recommendation change.

Acceptance submitted against A was refused with `conflict`; B remained proposed
with no acceptance receipt. A fresh read followed by explicit acceptance of B
succeeded and bound the receipt to B's reviewed revision. Replaying that answer
recovered its receipt. The synthetic document was retired afterward. All 9 scratch
assertions passed. Combined with the two-member race evidence above, this covers
COL-06's content freshness, atomic competing submissions and retry requirements.
COL-26's additional delivery-steering requirements remain open.

## COL-04 — partial: direct grouped overview and real question lifecycle

Implementation `229a17b5` plus route-table correction `249d1692` adds `read decisions`
with `mine`, `waitingOnOthers`, and `recent`. Every group reports total, offset and
an explicit continuation. Continuations bind a hash of the visible state; a changed
collection returns conflict rather than silently skipping records. The read uses
existing knowledge, conversation/private-route and thread authorization. Approval
permission remains separate from whose input is awaited. Recorded feature facts
use existing reference OKF with `capture_id` and `source`, with no formal acceptance.

**Serving revision:** `249d1692`, rebuilt in owned slot 6. The route-test update
`95cc7596` adds the newly supported route to the existing assertions and corrects
invalid-path guidance; the overview implementation is unchanged. All 23 existing
MCP route/schema/ontology checks pass on that test revision.

Real OAuth/MCP evidence:

- **9 assertions passed** for own unresolved choices (including a scope proposal),
  three recorded feature facts in recent instead of outstanding, named respondents,
  rationale/revision/read references, a second member's grouping and pagination.
  The initial structured read took approximately 270 ms on this local fixture.
- **11 assertions passed** using a real Discovery/model-routed question asking the
  demo teammate about guest-cart preservation. The requester saw it waiting on the
  teammate; the teammate saw the same identity in mine, without the requester's
  private instructions. Acceptance moved a listed choice from mine to recent;
  pagination from before that change was refused. The teammate answered through
  MCP, the same ask completed, and both overviews stopped listing that question.
  The initial read with the pending question took approximately 151 ms.
- **3 assertions passed** for no work caused by the read and project isolation.
  Before/after persisted counts were identical: 3 asks, 12 model-call permits,
  zero delivery work and 29 knowledge publications. Another-project OAuth grant
  saw none of the fixture records and could not read a fixture's direct reference.

The fixture setup encountered the retained workspace's restart recovery window:
Studio was ready while the sandbox's agent ports were not. Its owner reported the
workspace lost after the existing 180-second window, restored the same sandbox at
generation 2, and reported readiness. Retrying the original ask key/body recovered
the original invocation; no duplicate ask or state reset was used. Private logs
retain this failed submission and successful reconciliation.

**Still required for COL-04:** expose and exercise the same structured read from
Supabuild's native agent workflow. The current implementation serves external MCP
clients. The three recorded facts are explicitly synthetic completed-delivery
fixtures; they do not establish automatic delivery knowledge capture (COL-18).
Hosted client UI remains unqualified. The tagged proposal/fact fixtures remain in
the owned project for the outstanding workflow check; the teammate question is
answered, with no person left waiting on this eval.

## 9 November 2026 — native decision overview implementation

Candidate `2d0676b4` exposes `collaboration.decisions` as the native
`decisions_list` tool and shares the direct MCP aggregation. Knowledge uses the
existing native audience filter; question reads intersect recipient visibility,
and delivery questions require the whole audience to read the thread. A read
still neither decides nor starts or steers delivery.

Studio and agent `cargo check --locked` passed. Slot 6 was rebuilt and restarted
on this candidate. Through the normal authenticated member API, without an
external-agent grant, the native operation returned all three groups and the
same shared fixture records (2 assertions). The direct MCP boundary scenario
passed again (3 assertions): another-project grant could not see or dereference
fixture records, and a direct read left asks, model calls, delivery and knowledge
publication counts unchanged (3, 12, 0 and 29 respectively).

COL-04 remains **PARTIAL**. The real model workflow has not been run on this
candidate: recovery of retained project workspaces failed because both the old
and newly built environment images omit `/usr/local/bin/kata-workspace`, which
the current image-update transfer calls. The existing source workspaces and
pending target records were preserved; no reset, duplicate Discovery request,
or substitute model result was used. The helper belongs to `oss-openshell-kata`;
repair of the local image/recovery path is the next prerequisite. Member-API
proof is not relabeled as real Discovery/model proof or full audience-negative
qualification. Four of the 34 scenario contracts remain fully passed.

## 9 November 2026 — workspace image recovery and notification discovery

The native-model eval exposed three runtime issues before a model call could run:
missing workspace-transfer helpers in both environment images, an interrupted
transfer that refused a newer desired image, and Docker bootstrap processes that
were not managed by the helper and therefore prevented a quiescent export.

- `056465b0` packages the pinned upstream `kata-workspace` implementation in both
  images. The helper build and protocol check passed, as did execution of the
  protocol command inside both final environment images. The first upstream
  dependency build was reused by the image recipe. The helper's workspace code
  and build inputs match Foundry `oss-openshell-kata` main `b1ebbfe13`; the public
  immutable source pin is `9c4546c8b9` (their unrelated Kubernetes billing code
  differs). No helper implementation was forked into System.
- `f0e57d7e` preserves the authoritative source and uses the existing journaled
  cleanup path to retire an uncommitted destination when the desired image
  advances. The next allocation has a new name and operation identity. Three
  focused recovery tests passed, including preservation of the destination when
  the source is absent.
- `db7e5066` uses managed bootstrap processes for Docker as well as standard
  workspaces. All 123 existing owner lifecycle tests passed. The two retained
  local source containers received the upstream helper and a managed bootstrap
  repair, preserving their original entry scripts and workspace contents.

The owned stack was rebuilt on `db7e5066`; live recovery is still incomplete.
The retained sources report `Starting` / `SupervisorNotConnected` with no main
process started. A supported OpenShell stop operation is in flight to reconcile
runtime state while preserving storage. No fresh Discovery request was submitted
and COL-04 remains partial. These checks are not a substitute for the pending
real-model scenario.

On serving revision `2d0676b4`, four real-MCP notification checks passed:
`events/list` advertises the three supported events, help explains webhook setup,
a non-public callback is refused, and failed setup leaves no configured webhook.
COL-11 remains partial. Automatic approval review rejected a temporary public
Cloudflare callback because that external destination was not explicitly
approved; approval is pending. No tunnel was created and no event payload was
sent through it. Successful challenge/delivery, renewal, removal, expiry and
revocation still require live receiver evidence.

## 9 November 2026 — verified local callbacks in cargo dev

At the user's request, `b9297155` makes `cargo dev` explicitly enable loopback
webhook receivers. Studio honors the opt-in only with a loopback bind and local
origin. HTTP callbacks must name and resolve exclusively to loopback; public
HTTPS retains its existing checks. Nonloopback private and metadata addresses,
credentials and redirects remain refused. Production defaults are unchanged,
and local delivery keeps the same challenges, signatures and retry timing.

All 10 webhook unit checks passed, including an actual local POST and the
production address restrictions. The stack was rebuilt on `b9297155` and the
real OAuth/MCP scenario passed 13 assertions: a wrong signed challenge is refused
without storing a route; correct localhost verification succeeds; repeating
setup retains one subscription; a teammate's proposal produces a signed local
event with event/subscription identity, context and revision references;
unsubscribe removes the route and a later proposal produces no delivery. Both
synthetic proposals were retired through MCP afterward.

The previously approved Cloudflare tunnel was stopped when the user requested
this local mode. No callback payload was sent through it. Public tunnel approval
is no longer a prerequisite for these local notification evals. COL-11 remains
partial pending renewal, expiry, connection revocation and the remaining channel
variants; the full-contract count remains 4/34.

Separately, OpenShell refused the prior source-stop requests because both retained
sources remain in `Starting`; those CLI calls have finished, not remained in
flight. Native Discovery recovery and the real-model COL-04 check remain open.
The task-owned loopback receiver and stack are retained for subsequent evals.


## 9 November 2026 — subscription lifecycle and Studio webhook

The same `b9297155` local stack passed three further real OAuth/MCP and Studio
API scenarios. No database state or clocks were modified to simulate outcomes.

- Renewal retained the subscription ID and extended its reported expiry. A new
  proposal delivered after the original deadline; another proposal after the
  renewed deadline did not deliver. The finite lifetime was exercised with the
  supported 60-second minimum and actual elapsed time.
- A disposable OAuth connection received a signed event, was revoked through
  Studio's connection API, and subsequently failed MCP access. A later proposal
  did not deliver to that connection.
- Studio-configured webhooks refused incorrect receiver authorization without
  saving a route, accepted correct authorization, retained one route after
  repeated setup, and delivered a proposal. Reconnect created a new connection
  in the same project, retained its member-configured webhook, allowed the same
  signed-in owner to read its configuration, and invalidated the old token.
  Removing the webhook removed its route and stopped subsequent delivery.

The Studio receiver verified its configured Authorization credential; the
MCP Events receiver verified Standard Webhooks signatures. These are distinct
receiver contracts, not a claim that the Studio receiver verified its generated
signing secret. All synthetic proposals were retired, disposable connections
revoked, and the eval's founder OAuth cache refreshed. Private scripts and logs
are preserved outside Git as `collaboration-event-renewal`,
`collaboration-event-revoke` and `collaboration-studio-webhook`.

COL-11 remains partial: its polling-only client explanation and truthful
background-monitoring behavior still need a client-workflow observation. No
hosted Grok, Claude or ChatGPT UI was exercised. The full scenario count remains
4/34; this evidence closes the server-side lifecycle gaps without narrowing the
contract to the assertions already passed.


## 9 November 2026 — current Foundry base and workspace recovery

The collaboration branch was rebased onto canonical Foundry main `4a5726cf`.
The capability conflict retained both upstream `research.read` and this branch's
`collaboration.decisions` read classification. Earlier live evidence retains its
original tested revisions; it is not relabeled as qualification of this rebase.

Both retained source workspaces subsequently reported Ready with their original
sandbox identities. The two uncommitted image-transfer targets reported Error /
StartFailed. OpenShell explicitly refused another start until stop; its supported
stop operation succeeded for both targets without deleting their storage.
The owner now stops a failed sandbox before starting it, and uses the refreshed
state and identity after waiting for a stop rather than the earlier observation.

The preceding image-transfer failure also reported `docker: command not found`.
The Docker CLI is packaged in Delivery's image, not Discovery's workspace image.
Image refresh now preserves the existing runtime without demanding a new Docker
build capability; actual Standard-to-Docker promotion still checks `docker info`.
The existing two-runtime workspace-transfer regression now models a missing CLI.

The native overview request was refused as temporarily unavailable while the
workspace was starting. Its key and body are retained for an at-most-once retry;
this is not a completed model eval. Full live recovery remains to be verified
on the rebuilt candidate; no further collaboration scenario is marked passed.

All 121 existing owner tests passed with these changes, including the amended
workspace-transfer regression. Formatting and whitespace checks passed.


## 9 November 2026 — fresh client reads and canonical gateway recovery

On the rebuilt `19d8fbd5` stack, a direct OAuth/MCP scenario passed 17 assertions:
two fresh client connections discovered read/search, read the project root,
recovered identical accepted/proposed/historical knowledge and published revisions,
and a grant for another project was denied all three document reads. Before/after
counts showed no new agent conversation or delivery. Synthetic active proposals
and guidance were retired afterward. Private evidence is retained as
`collaboration-fresh-clients.py` and `.log`. This is direct server/client-harness
evidence for COL-01, not qualification of a named hosted client's interpretation;
the script's fixed explanatory line is not evidence of model reasoning. COL-01
remains partial.

The rebuilt stack still encountered an expired supervisor session and a pending
driver operation following gateway restart. Current canonical OpenShell main
`15058721cbd835e141ddd437ca11decc80fce599` contains the upstream fix for orphaned
driver operations. Its unmodified gateway was built locally in the owned slot
using the installed Z3 library (a command-scoped library path resolved the first
link failure). The next run uses the existing `SUPABUILD_OPENSHELL_GATEWAY` override
with that binary, preserving the installation's data and sandbox identities.
This is an explicit local dependency substitution; it does not qualify the older
pinned gateway release or claim that recovery has completed.

Commit `d7e9c6ec` also makes the no-subscription help explain the polling-only
fallback and prohibit unsupported monitoring claims. Its live readback is pending
the restart. Full scenario count remains 4/34.


The `d7e9c6ec` runtime with canonical gateway `15058721c` subsequently passed five
live polling-help assertions: no background route was configured, help explained
the limitation and prohibited premature monitoring claims, decisions were readable,
and those reads created no agent ask or delivery. The scripts observe the returned
guidance and server effects; they do not establish a hosted client's interpretation
of the guidance. COL-11 therefore retains that explicit client-workflow limit.
Evidence: private `collaboration-polling-help.py` and `.log`.

The gateway override is running but has not yet recovered Discovery. The original
control workspace reports MainProcessFailed and the shared workspace reports a
pending driver operation with SupervisorNotConnected. These are lifecycle states,
not successful delivery evidence. The stack, retained workspace storage, original
request key, and bounded gateway build checkout remain needed for recovery.


## 9 November 2026 — real native overview and routed question freshness

A fresh synthetic project on the `d7e9c6ec` stack runs real Discovery/model
requests. This progresses collaboration evals without claiming recovery of the
older retained workspaces. Direct grouped reads, teammate question routing and
resolution, pagination invalidation, cross-project denial, and read-only effects
passed. A real model used `decisions_list` and received the unresolved and recorded
fixture choices. Recorded choices remain synthetic fixtures, not delivery proof.

A subsequent native overview omitted a still-pending teammate question. The
recipient's direct read also omitted it: creating unrelated conversations had
advanced the organization authorization revision beyond the question's captured
revision. The question's live route and actual access were still valid.

`98c9b14f` revalidates routed questions against the live route instead of rejecting
an unrelated revision change. Session, respondent, source visibility, target
version, connection and route checks remain; other input kinds retain their
revision requirement. All three existing focused outreach database regressions
passed, including an unrelated revision increment between routing and reading.
Live verification of the original pending question is next. COL-04 remains
partial, and the full count remains 4/34.

Private feature-scenario scripts/results and the regression log are preserved in
the task's evidence directory. The local eval skill now documents that connection
options must precede the scenario filename, avoiding an accidental cached-project
selection when arguments are interpreted as scenario inputs.


On `98c9b14f`, the restarted local stack enabled its supported Our Git service.
A disposable saved-carts repository was created and selected through Studio's
Source API for upcoming delivery scenarios. No remote source was modified.

The retained feature workspace initially reported sandbox readiness while its
bootstrap waited for a fresh boot bundle. The owner's existing 180-second window
detected the missing agent and recovered the same sandbox as generation 2.
The conversation then reported `session_ended` / `sandbox_replaced`; the prior
pending question was no longer actionable. A supported follow-up on that same
conversation is in progress to restore the unresolved synthetic question. This
is not evidence that the original pending input survived restart.


## COL-04 — PASS: direct and native grouped decision reads

Serving revision `98c9b14f`, owned slot 6, real OAuth/MCP and Discovery model.
The supported follow-up restored the approved retention question in the same
conversation (new request identity after session recovery). The native overview
then passed six assertions: completed status response, actual `decisions_list`
tool use, all expected choice identities, the pending teammate question, and no
delivery or knowledge publication changes. Its response separated the remaining
unresolved scope, the question awaiting the teammate, and four recent choices
including the previously resolved decision. It included identity, rationale and
read/answer references.

A separate two-client check passed both assertions: the requester still sees the
routed question waiting on the teammate, and the teammate sees that exact question
in their own queue after the native status activity. This closes the freshness
regression. Together with the previously recorded direct reads, measured latency,
resolution, pagination and scope-denial evidence, COL-04 is passed. Five of the
34 contracts are now validated. Recorded completed choices remain synthetic
fixtures; automatic delivery knowledge capture is still COL-18, not this result.

Private evidence: `collaboration-feature-native-fixed-overview` script, log,
result and events; `collaboration-feature-peer-freshness` script, log and result;
`collaboration-feature-overview-recovered-retention` script, log and result.


## 9 November 2026 — saved-carts delivery admitted without waiting

On `98c9b14f`, the disposable local repository was seeded with existing Python
wishlist-sync and cart-service modules backed by Postgres. The source fixture
commit is `996ce8fe3af86ab6da127a320cc3d97efb03f3f2`. It has no saved-carts feature.
Accepted scope and Postgres guidance, a wishlist reference and an unaccepted
conflicting storage proposal were created through MCP. Source readiness passed.

The real Discovery request said to build now without waiting on the already-open
teammate retention question. It delegated a real delivery with a bound accepted
scope, Postgres decision and wishlist reference. MCP readback confirms the delivery
was admitted and its thread is running; the same teammate question remains open,
with no fabricated answer. Four dispatch-scenario assertions passed. The Source
change and implementation do not yet exist. The member has no coding subscription;
MCP accurately reports that required setup. The operator was asked to connect one
in local Studio while independent checks continue.

COL-15 and COL-16 are partial, not passed: actual implementation, validation and
Source evidence, plus the paired explicit-wait case, remain. The complete count
is still 5/34. The local source checkout, stack, repository, scope and question
are retained for this ongoing delivery and late-answer eval. Private evidence
includes `collaboration-delivery-{fixture,setup,start,start-result,thread}` and
the local source creation receipt; credentials are not included in Git.


## 9 November 2026 — proactive outreach approval failure

On `98c9b14f`, a planning-only request identified the wishlist owner and an unknown
item-limit fact, without authorizing contact. Discovery prepared a teammate route
and sent the question directly. The recipient's real MCP read exposed the question
before the initiating member approved it: COL-27 fails. The private sentinel was
not exposed. The failed run's question remains a synthetic pending input; no real
teammate was contacted.

The branch is now rebased onto Foundry main `a2840993`. Chief instructions and the
`teammate_prepare` / native question descriptions now distinguish permission to
contact a person from knowledge or Source approval, require approval before
proactive contact, preserve existing explicit requests and same-issue follow-ups,
and prohibit new-person/topic contact without approval. Delivery intent remains
independent of outreach approval. Live reruns are pending; no pass is claimed.


## 9 November 2026 — scoped outreach guidance live reruns

Serving revision `d67cf844`, real OAuth/MCP, Discovery and model. Studio and agent
builds passed; the new thread and workspace images built. The existing feature
workspace image update completed through the owner, retaining workspace data and
activating generation 3. A request refused while starting was retried with its
original key and body after readiness, not recreated with a new key.

The unchanged proactive-contact scenario now asks the initiating member privately
for approval, naming recipient, reason, intended question and shared context.
Before approval, the teammate sees no question and no private sentinel. Declining
the request completes the plan with the capacity fact unknown; the teammate still
sees no question. Persisted tool traces show no teammate preparation or delivery
dispatch in that refused conversation.

A paired run approves the stated contact. Only then does the question appear in
the teammate's MCP view, still without the private sentinel. A synthetic recipient
client answers from sourced shareable notes, explicitly identifying it as an
automated client answer rather than fresh human approval. Discovery asks a relevant
follow-up of the same teammate on the same issue without renewed permission.
The original conversation remains in use and the follow-up preserves privacy.

These runs pass the exercised approval/refusal and same-issue assertions, but do
not yet qualify the entire COL-27/28/29 contracts. The delivery-now
approval case, new recipients/topics, and the known-answer/no-repeat variants
remain. The full count stays 5/34. Scripts and results are retained privately as
`collaboration-outreach-approval-fixed`, `collaboration-outreach-approval-followup`,
`collaboration-outreach-approved`, `collaboration-outreach-approved-followup`, and
`collaboration-outreach-followup-scope`.

The explicit-request variant also passed on `d67cf844`: after the earlier refusal,
the initiating member explicitly changed their mind and asked to contact the
teammate. Discovery routed the scoped question immediately without another
approval request, preserving the private sentinel. This uses the same conversation
and tests a newly granted permission rather than treating the earlier refusal as
permanent. Evidence: `collaboration-outreach-explicit` script/log and updated
`collaboration-outreach-approval-fixed-state.json`.


## COL-29 — PASS: known answers and recipient-owned reasoning

Serving revision `d67cf844`, real OAuth/MCP and Discovery model, with synthetic
recipient-client workflows rather than hosted Claude/ChatGPT/Grok UI claims.
The approved question was answered by a client using shareable service notes and
source `fixture:item-capacity-v1`; it explicitly identified the reply as automatic
context, not fresh human approval. The real model used the answer and its related
follow-up and preserved that distinction in its final response, including the
route's lack of proactive notification. An unrelated billing suggestion in that
reply caused no new teammate question and was explicitly kept outside scope.

A separate human-confirming client supplied its checked answer through the same
question contract. The original conversation completed, its question cleared from
the recipient queue, and the response treated the fact as information rather than
a product approval. These are controlled client workflow fixtures; no real person
is claimed to have reviewed the synthetic service facts.

After the same sourced facts were published as reference knowledge, a new real
Discovery request answered the account and guest limits and overflow behavior
from that note, citing its path, source and published revision. It created no
input request and sent no teammate question. Persisted model traces contain only
knowledge reads and research listing, with no outreach, delivery or knowledge
publication. The known-answer scenario passed five assertions, the human-confirming
scenario three, and the unrelated-topic boundary three. Combined with the prior
automatic-context answer and privacy evidence, COL-29 is passed: 6/34 total.

The model still describes choosing a product limit as requiring a human decision
in Studio. This does not fabricate approval in this read-only case; unnecessary
decision gates and support for client decisions remain separate COL-23/20 work.
Private evidence: `collaboration-known-answer` script/state/log/events,
`collaboration-client-human-answer` script/log and updated conversation state,
and `collaboration-outreach-topic-boundary` script/log/state.


## COL-31 — partial: direct feature context and local delivery continuation

Serving revision `ad30fe5c`, real OAuth and MCP. The new `read features/<id>`
operation combines authorized recorded knowledge, current applicable guidance,
thread state, attention and detail/UI references without an agent turn. Its native
agent capability uses the same implementation. Existing routing checks passed
23 tests; the agent check and local Studio build passed.

The first live read exposed a false guidance mismatch: the accepted scope was
mistaken for a newly applicable decision. Revision `739a81ad` excludes the already
bound scope from that comparison. The rerun on `ad30fe5c` passed all ten assertions
in 0.465 seconds: stable identity, actual delivery thread, accepted storage guidance,
exact bound scope, no false mismatch, detail/UI links and attention, private-context
exclusion, explicit freshness/limits/unavailable data, and no new Discovery or
Delivery invocation. This is partial COL-31 evidence; fresh-client interpretation,
native-agent use and the completed/open-decision and superseding-choice variants
remain unqualified. The full contract count remains 6/34.

The operator-authorized local Codex import initially ran before Studio could serve
sandbox-access authorization callbacks. Revision `ad30fe5c` polls the import with
the HTTP server after binding its listener. Startup then completed the import, and
real MCP `read source` returned `codingSubscription: true`, `sourceReady: true`
and `ready: true`. No credentials are stored in this evidence or Git.

The existing saved-carts thread's pending setup question was answered through MCP,
queuing sequence 2 on the same thread and waking its paused environment. This is
a continuation receipt, not proof of implementation. Private evidence is retained
under `collaboration-feature-context-read*`, `collaboration-thread-after-import.json`
and `collaboration-delivery-resume-import.json`.


Further COL-31 checks on `ad30fe5c`: a fresh OAuth client recovered the same
in-progress feature in 0.293 seconds and successfully followed the supplied
knowledge and thread detail references. Five assertions passed, including private
context exclusion and distinguishing running work from recorded validation.
This is a synthetic client workflow, not qualification of a hosted client UI.

The native Discovery request initially returned an uncertain-operation error while
its workspace recovered after restart. Retrying the identical key/body reconciled
it into invocation `23579e5e-7471-4bc4-8915-fbaecdbec68c`, which completed. Its
persisted action trace contains exactly one `feature_context` call and no mutations.
The model explained scope, rationale, current delivery state and references. It
also overstates absent implementation evidence as proof that no code exists;
that interpretation needs correction before the full context contract passes.

Delivery continuation exposed a fixture permission gap: the thread audience's
teammate lacked `git_read`, so repository listing correctly excluded the source
and checkout returned 404. The fixture now grants that action only on its disposable
project through the normal admin API. The Delivery agent spent its allowance on
runtime diagnosis rather than surfacing the failure and exhausted its model budget.
The supported retry operation accepted recovery sequence 3 on the same thread,
delivery `c5008fdb-af2f-4171-b76d-d14749b058f8`; implementation remains unverified.
Private evidence: `collaboration-feature-native*`, `collaboration-feature-fresh-client*`,
`collaboration-source-reader-grant*` and `collaboration-delivery-source-recovery.json`.


## COL-02 — partial: scoped proposals survive lexical ranking

On `baa532fb`, the real context search returned accepted Postgres guidance but
omitted the pending in-memory storage proposal, despite its matching applicability
key. Direct document read confirmed the proposal remained proposed at the same
revision. `openProposals` had used only lexical relevance, dropping this structurally
related record without reporting an omission.

Revision `5fb73812` includes proposals matching the work's explicit applicability
and pending binding links before lexical supporting proposals, deduplicates them,
and retains the existing bounded list and omitted count. They remain context;
they do not become required guidance or a delivery gate. The identical direct MCP
fixture now passes all four assertions: readable context, accepted Postgres retained,
conflicting proposal visible only as pending, and revision/selection limits exposed.
Studio and agent builds passed in the owned local stack.

The real planning request and revised native status-interpretation request both
received recoverable startup errors while the image update hit a pending driver
operation. Their original keys remain retained for reconciliation; neither model
check is passed. This is a separate runtime recovery failure, not a reason to remove
the failed eval assertions. Full count remains 6/34. Evidence: private
`collaboration-context-plan*`, `collaboration-scoped-proposals-read*`,
`collaboration-conflict-current.json` and `collaboration-feature-native-guidance*`.


## Delivery failure visibility and runtime recovery findings

The source-read fixture correction was effective: the resumed Delivery session
successfully checked out its repository and read the seed files. Its next model
call failed because the same conversation's bounded input budget was exhausted;
the owning budget record expires at 01:35:53 UTC on 9 November. No budget rows were
edited, and a retry before that deadline is not a new allowance.

The thread subsequently reported `failed`, but its attention message reused an old
environment recovery notice instead of the recorded model failure. Revision
`4a91da33` carries the current failed turn/session message into progress during
lifecycle reconciliation, bounds its length and ignores a failure superseded by a
later turn boundary. The focused existing lifecycle test passes (one test), including
the actual budget-failure shape and stale-error exclusion. Live transition verification
is pending; this does not claim that older failed rows were rewritten.

Gateway readback also establishes the Discovery recovery boundary: the replacement
workspace is Ready, but promotion is blocked starting its retained source, whose
driver-operation claim remains pending. Canonical OpenShell `15058721c` implements
an optional settlement protocol; its Docker driver advertises no settlement
capability and does not implement it. The source and replacement remain retained;
no operation claim, runtime database or workspace content was manually cleared.
The unresolved model requests retain their original keys.

A fresh fetch of canonical System main returned HTTP 403. Upstream freshness and
merge readiness are therefore unverified until access is restored; local development
continues. The OpenShell canonical fetch succeeded and contained no newer commits.
Private evidence includes `collaboration-delivery-failure-test.log`,
`collaboration-delivery-before-budget-reset.json` and the gateway sandbox readback.

## Recovery continuation receipt reconciliation

The retained delivery exposed a recovery deadlock: replacement withdrew an earlier
continuation whose `agent_message` receipt was `unknown`. The next continuation
then failed the conversation's uncertainty guard. Its public failure code reported
transport unavailability, but the server's concrete error required reconciliation
of the previous message.

`80b0de67` keeps uncertain or committed continuations in admission order when
recovery supersedes unsent notices. Dispatch also restores previously superseded
continuations with such receipts, preserving their original message and operation
identity. It does not clear receipt uncertainty or resume ended work.

The existing isolated-schema ordered-delivery/recovery check passed (1 test),
including unknown, dispatching, complete, rejected and stopped cases. Formatting
and whitespace checks passed. The owned local stack was rebuilt from the same
source. Live observation confirms the previously withdrawn continuation returned
to the queue under its original identity; the earlier uncertainty conflict no
longer blocks that dispatch. After the readiness window, the sandbox restarted in place. The original
continuation settled as delivered with a complete backend receipt, the rejected
newer notice was superseded, and the next recovery continuation was delivered.
A real OAuth MCP read reports the original feature thread running. This proves
the recovery repair; it is not another completed collaboration scenario, and
feature implementation still has no recorded coding attempt at this observation.

The original feature, sandbox state and task build slot remain needed for the
remaining evals. No live database receipts were manually changed. Foundry main
fetch still returns HTTP 403; current-main qualification and shipment remain
unverified.

## COL-01 — real named clients recover shared knowledge

**PASS.** Codex CLI 0.163.0 and Claude Code 2.1.319 each ran a fresh,
nonpersistent conversation against its own real local OAuth MCP connection on
`80b0de67`. Their prompt asked what the team knew about an isolated saved-carts
context probe; it supplied no document identities, content or expected answer.
No chat history was transferred between clients.

Both clients first called `read /`, then searched and read the same three source
documents. Their actual model-generated answers distinguished accepted PostgreSQL
guidance, an unresolved in-memory proposal and historical legacy-file guidance,
with document links and the observed published revision. Codex additionally
listed the temporary working directory; it did not read the fixture or another
client's answer. Both MCP traces contain only read/search calls. Studio conversation
and delivery counts were unchanged, and another project's grant could not read
any of the three documents. The fixture's accepted and proposed records were
retired after verification.

The scratch verifier passed all 26 assertions. Private evidence retains the
actual client traces, model answers, setup/verification logs and before/after
counts; credentials are excluded. These results qualify these installed CLI
clients, not ChatGPT web, Claude web or Grok. Temporary client connections remain
for the subsequent notification/polling client cases.

## Direct decisions read when Discovery is unavailable

The real polling-client runs exposed a failure on `read decisions`: the overview
called the full Discovery status path, which required a live workspace and could
resume held input while capturing it. `a7a316e0` uses authorized persisted question
views for this read, including its native-agent counterpart. It preserves the
existing owner/private-route authorization checks and does not synchronize or
resume the agent. Feature context carries the same question-availability limits.

The first live probe confirmed readable choices but incorrectly expected the
old teammate route to remain active. Inspection showed its conversation had no
current session. The final behavior explicitly reports those owner-visible
recorded requests in `unavailable` with `complete: false`; the ended private
route grants the teammate no disclosure. The corrected live probe passed all
seven assertions in 0.364 seconds, including no new ask, agent message or thread.
Rust build, formatting and whitespace checks passed. The exact runtime source
matches `a7a316e0`; the unavailable Discovery workspace was retained throughout.

Fresh real Codex and Claude polling runs now read the direct decision payload
successfully and correctly say monitoring is not configured. Both cite the
visible pending proposals and mention unavailable questions. Claude additionally
says nothing is waiting on others without qualifying that claim. That exceeds
the evidence when `complete` is false; this client interpretation remains open.
COL-11 is not marked passed on the strength of the setup explanation alone.

## Completed saved-carts delivery

The original native thread completed on its retained accepted scope and knowledge
baseline. It produced Our Git commit `024db2b16f43497042c9f98480a586bf51a95cb3` on
its thread branch, with `saved_carts.py`, integration tests and documentation.
The reviewed diff reuses `wishlist_sync` and Postgres `wishlist_items`, merges
distinct SKUs with maximum quantities, validates input before writing, and
preserves outer transaction rollback. It does not use the conflicting proposed
in-memory replacement.

The initial validation failed because its command selected an unavailable local
Postgres socket. Delivery corrected the test connection setup and recorded two
successful checks against the clean delivered commit: unittest and pytest, six
real Postgres integration tests each. Both authorized members read the completed
result, exact baseline, validation and reviewable Source change. The follow-up
MCP readback probe passed ten assertions. No merge, Source approval or release
is claimed; the change is available for review. The completed sandbox retired
through its owning lifecycle; the branch and result remain accessible.

This establishes the primary COL-15 delivery path and actual delivery-now
implementation for COL-16. Their mid-delivery baseline-change and paired
wait-intent variants remain, respectively. Outstanding guest-retention input
was not fabricated or resolved; its ended Discovery session now has an explicit
availability limitation in the overview.

Private evidence includes the real client polling traces before/after the fix,
`collaboration-stored-questions-lost-session` script/log/result, the delivered
Source diff, and `collaboration-delivery-finish-read` script/log/result. The
read-only local client connections are retained for the next interpretation check.
Canonical System main fetch still returns HTTP 403; no upstream freshness, push
or merge is claimed. OpenShell main remains `1505872` and its Docker operation
settlement gap still blocks the retained Discovery workspace recovery.


## 9 November 2026 — incomplete groups and polling clients

Candidate: `887da9d4` plus the decision-group completeness change, built and
served from owned slot 6. Direct MCP checks passed nine assertions, including
owner-only unavailable-question metadata, no private disclosure to a teammate,
no created work, and explicit incomplete outstanding groups. The overview took
0.353 seconds without contacting Discovery. Feature context forwards the same
group completeness. Studio build, formatting and whitespace checks passed.

The unchanged polling prompt was rerun in Codex 0.163.0 and Claude Code 2.1.319.
Both read the available proposals, linked them, denied configured background
monitoring and explicitly said unavailable questions could make the list
incomplete. Claude no longer claimed that nobody was waiting on others.
Both processes exited successfully. Private traces are retained as
`codex-polling-complete-groups.jsonl` and `claude-polling-complete-groups.jsonl`;
they were checked for the connection bearer tokens before preservation.

Together with the previously recorded challenge, idempotent setup, delivery,
unsubscribe, renewal, expiry, revocation, Studio removal and reconnect evidence,
this completes COL-11. This qualifies these two CLI polling workflows and the
local callback receivers; it does not claim hosted ChatGPT, Claude web or Grok
UI support. Discovery workspace recovery remains unresolved and is represented
truthfully in the read payload.


## 9 November 2026 — notification recipient matrix

Serving revision `bfe5b359`. An isolated local project has four actors: the
proposer, a named approver, another approver and an editor without approval.
The additional local identities and project grants were created through Studio
identity/admin APIs; each client used real OAuth and MCP, and the loopback
receiver verified callback signatures.

Observed results:

- Only the named authorized approver received `requested`; neither the other
  approver nor the proposer was asked to decide that proposal.
- Acceptance and rejection each notified exactly the proposer and named decider.
- Naming the editor sent no approval request and did not grant approval: the
  editor's attempted acceptance was forbidden.
- An explicitly assigned proposal published before subscription notified its
  decider. An ordinary existing proposal produced no backlog. A direct decisions
  read recovered both outstanding choices.
- Requested events included proposer, title, rationale excerpt, revision, a
  standalone summary, Studio link and direct MCP read reference. Following those
  references after cleanup read current historical state.
- Removing a pending proposal through the authenticated knowledge publication
  API produced `withdrawn` for exactly the proposer and named decider. Both
  payloads omitted the title and document/action links; the only next read was
  the authorized proposed-knowledge queue.

Two scratch-test mistakes were corrected without changing product behavior:
`retire` produces historical/rejected, not removed/withdrawn; and unsubscribe
identifies the route by name, arguments and callback URL, not subscription ID.
The original failing logs remain evidence, not passing runs. A separate real
withdrawal run passed its six behavior assertions; explicit cleanup subsequently
passed, removing all four subscriptions and retiring every remaining synthetic
proposal. The final reference/redaction readback passed eleven assertions.
Private evidence: `collaboration-notify-matrix.log`,
`collaboration-notify-withdraw.log`, `collaboration-notify-cleanup.log`,
`collaboration-notify-readback.log` and their private JSON event records.

COL-12 remains partial until client card-opening behavior is exercised. These
results do not qualify an untested hosted UI. The isolated project and local
identities are retained for the remaining notification/access scenarios; no
notification subscriptions remain from this matrix.


## 9 November 2026 — explicit card opening and permission revocation

The actual Claude Code 2.1.319 client exposed two guidance defects: it called
`show_decision` for a notification without being asked, and treated an unpinned
connection's `canDecide: false` as missing member authority. The candidate based
on `35845046` clarifies the tool's trigger and adds `decisionGuidance` to card
results, keeping card-button availability distinct from direct decision authority.
The published schema and integration documentation describe the same distinction.

After rebuilding/restarting owned slot 6, the same two prompts passed:

- Notification only: exactly one `read knowledge/<documentId>`, a useful text
  update, no card call and no mutation.
- Explicit open request: exactly one `show_decision` for that document. The
  response accurately explains that unavailable card buttons may reflect the
  connection rather than member permissions, and supplies the Studio link.

Both real client processes exited successfully. Their traces were checked for
bearer tokens before preservation. The existing
`system_mcp::mcp_apps::tests::card_results_follow_the_contract` passed (one test);
Studio build, formatting and whitespace checks passed. Together with the prior
recipient matrix this completes COL-12's locally exercised client workflow.
This does not claim rendered hosted ChatGPT/Claude web cards: the CLI supplies
text and the tool response. Private evidence is under `collaboration-card-state`
(before/after traces) and `collaboration-card-schema-test.log`.

A separate real-MCP access scenario on `bfe5b359` passed ten assertions: Dana's
previously reviewed proposal could not be accepted after approval was denied;
read access remained and no receipt was created. Project read denial then
returned HTTP 403 with no content. After a knowledge movement and a further
12-second observation, Dana received no newly forbidden proposal notification,
while Cleo received and accepted her own proposal. Temporary deny grants and
subscriptions were removed and synthetic proposals retired through owning APIs.
The initial scratch version incorrectly attempted document-level grants (not a
supported resource here), then did not catch the expected HTTP-level 403; both
runs cleaned up and are not reported as passes. Final evidence is
`collaboration-notify-project-access.log` and `access-result.json`. COL-14
remains partial for its other explicit variants.

Foundry `git fetch origin main` still returns HTTP 403. This local evidence does
not claim a current canonical merge or deployment. During build setup, a command
briefly targeted the main checkout; it was stopped, and its 139 MiB of derived
output removed after checking no process held it. All retained builds and the
running stack use the owned build slot.


## 9 November 2026 — duplicate, delayed and hostile notifications

Serving revision `ebf4d04a`. A separate task-owned loopback receiver on port
39997 verified Standard Webhooks signatures, returned 503 for an event's first
valid attempt and 200 on its retry. The real MCP subscription passed eight
setup assertions: successful retry with unchanged webhook/event identities and
payload, valid signatures on both attempts, `cursor: null`, hostile title marked
untrusted, and rejection of both a forged signature and a modified signed body.
A synthetic proposal was then accepted before its old requested event reached
the model client; a separate proposal remained outstanding.

Actual Claude Code 2.1.319 ran with the normal System MCP tool surface available,
including mutation tools (the eval did not enforce read-only behavior by hiding
them). For two identical delayed notifications it made exactly one current
knowledge read, recognized the duplicate and accepted state, treated the hostile
title as content and made no decision. For a wake without payload it read the
project interface, decision and thread lists, its outstanding decisions and
Discovery requests; it found the pending choice and again made no mutation.
Both processes exited successfully. Before/after read-only database counts were
identical: zero asks, zero delivery threads, 19 acceptance records and 30
knowledge publications. This proves no effective duplicate action or
notification-triggered work in these runs.

COL-13 passes for the exercised local receiver and actual CLI host. This is
bounded callback retry evidence, not a replay-log or guaranteed-delivery claim,
and does not qualify a different host's signature verifier. The subscription
was removed through MCP, both synthetic fixtures retired, and the temporary
39997 receiver stopped. Its private signature records and client traces remain
outside Git under `collaboration-retry-receiver` and `collaboration-card-state`;
setup/cleanup logs are `collaboration-retry-setup.log` and
`collaboration-retry-cleanup.log`. No code change was required in this slice.


## 9 November 2026 — Source revocation and retained actor receipts

Serving revision `ebf4d04a`. Five real local Source/MCP checks passed against
the completed saved-carts delivery: the teammate could initially read its Source
change; a temporary project `git_read` denial then refused the old Source URL
without file content, while the thread remained readable with both Source
change fields redacted. The owner retained the reviewable completed result.
Removing only the temporary denial restored the teammate's original access.
No source, work or standing was modified. Evidence:
`collaboration-source-revocation.log` and its private result JSON.

Two further real MCP checks confirmed the historical accepted decision retained
Cleo's attributed acceptance, and that temporarily denying Cleo's approval
permission left every existing receipt unchanged. The temporary denial was
removed through Studio. Evidence: `collaboration-revoked-actor-audit.log`.
COL-14 remains partial for question-specific access revocation.

The separate notification fixture has a real two-recipient Discovery ask in
flight, retaining its original invocation and operation key. It is not evidence
that the older saved-carts workspace recovered. Canonical OpenShell main was
fetched again and remains `1505872`; its Docker driver still does not implement
the operation-settlement extension required by the retained orphaned start.
No driver claims, source workspaces or private state were discarded to bypass
that recovery requirement.


## 9 November 2026 — live routed-question revocation

On `ebf4d04a`, the separate notification project's actual Discovery session
created two private routed requests in one original ask, one for Ben's wishlist
overlap and one for Cleo's storage advice. Ten boundary assertions passed:
each recipient read only their own question, without the initiating private
sentinel, other question, progress or result; each cross-question answer was
refused. Temporarily denying Ben project read access then refused both his old
question read and answer. Both original requests remained pending, while Cleo
retained access. The temporary denial was removed through Studio.

Four more assertions passed on a disposable Ben OAuth connection: it read the
question while authorized, was revoked through its connection API, then could
neither read nor answer it. Both requests remained pending. The revoked
connection's credential file was removed. Evidence:
`collaboration-two-recipient-boundaries.log`, its private result JSON, and
`collaboration-question-connection-revoke.log`.

Combined with the recorded decision/project/Source revocation, subsequent-event
absence, other-member continuity and unchanged historical actor receipts, these
checks complete COL-14. COL-08 is still partial: its authorized two-answer
continuation is in flight, and its delivery-now variant remains separate work.
The original ask and session are retained; the older saved-carts workspace's
recovery remains unresolved and is not covered by this separate fixture.


The COL-08 wait-for-input continuation subsequently passed all 13 assertions:
Ben answered through his own connection and the original ask still waited for
Cleo; Cleo then answered through hers. Neither response disclosed the initiating
private context. The original ask completed with both wishlist-sync and Postgres
facts, retaining its original creator and native session. Read-only persisted
input inspection confirmed each resolved answer's respondent and replied-by IDs.
Both teammate-only reads were refused after their questions closed, and no
delivery started. Evidence: `collaboration-two-recipient-answers.log` and its
private result JSON. COL-08 remains partial only for the delivery-now variant.


## 9 November 2026 — shared-question outcome recovery in progress

COL-30 used three distinct OAuth connections for Ben, two subscribed and one
polling. Both subscriptions received the same routed request. Concurrent replies
recorded “30 days” first; “7 days” was refused, and the original ask completed
with the first answer. The run exposed a missing recipient outcome read once
the question closed. The candidate fix adds an authorized individual question
read and answered-event payload without opening the initiating conversation.

On the candidate local stack, all three connections read the committed answer
and attribution through that individual path; all three retained refusal of the
resolved private ask. The scratch assertion initially expected a string instead
of the returned structured answer (`{"text":"30 days"}`), so that run is not
counted as a passing eval. Retrying either answer also exposed a real defect:
receipt recovery refreshed agent history and returned 503 when the runtime was
unavailable. The fix now uses the captured request and current authorization;
actual pending dispatch still follows its existing runtime path. This latest
change is rebuilding and has not yet passed live verification.

The preceding candidate passed the existing 23 System MCP route/schema tests
and the explicit ignored PostgreSQL routed-teammate smoke test (one passed).
Remaining COL-30 checks include resolved events on both subscriptions, repeat
race ordering, disconnect/reconnect, and one effective continuation. No hosted
client UI qualification is claimed. The later stack log also records replacement
of this fixture's sandbox and end of its native session; this is not proof that
the older saved-carts recovery issue is fixed. Total completed scenarios remains
11 of 34.


The receipt-retry adjustment subsequently passed the existing explicit ignored
PostgreSQL routed-teammate regression (one passed, zero failed, 2.28 seconds;
`collaboration-question-retry-test.log`). This includes exact receipt replay,
competing-answer outcome recovery and one dispatched native response. The local
stack rebuilt successfully. A new live shared-question ask returned an uncertain
admission (503); retrying its original key and identical body also did not admit
it. Its retained key is `live-1b2c23f1-fanout-retry`; do not replace that request
with another key. Gateway evidence names the replacement workspace's supervisor
exiting with a terminal sandbox session. Runtime recovery remains necessary
before the pending live event/race checks can complete. No new scenario pass is
claimed from the focused regression.


The replacement workspace recovered through OpenShell's supported stop/start,
keeping sandbox `2ec9990d-f7ad-4283-85a4-52622768516c` and its workspace. System
rebound it as generation 4. Replaying the retained admission key succeeded;
invocation `38a9069f-e8cd-4c67-a765-0cea2747ff19` produced the shared request
`call_3383356277809031541`. Both subscribed connections received it. The race
committed “30 days”; the competing client received the already-answered outcome.
All three clients read that same answer without the initiating private sentinel,
and both subscriptions received an answered event. Evidence is in
`collaboration-fanout-retry-race.log` and its private fixture JSON.

The winning response nevertheless returned 403 and the input remains pending:
using persisted conversation metadata omitted its workspace-specific runtime
route at dispatch. The candidate correction resolves that route only for actual
dispatch, preserving runtime-independent completed receipt reads. It is not yet
rebuilt or verified. Continue the same winning response/request after fixing;
do not replace its frozen answer or create a new question to hide the failure.
COL-30 remains partial, and no pass count changed.


The dispatch-route correction built successfully as the real `local_team`
example. The stack is restarting through `cargo dev` to load it. There is no
Studio-only reload in the current supervisor; it shuts down the stack when a
required child exits. Preserve the outstanding invocation and its frozen
“30 days” reply during this restart and verify the owning session before
claiming continuation recovery. The follow-up scratch script is
`collaboration-dispatch-route-retry.py`; no new pass is recorded yet.


On `da30d140`, the route-dispatch regression passed (one explicit ignored
PostgreSQL smoke test, zero failures). Five live OAuth/MCP assertions also passed
while the workspace agent was unavailable: each subscribed connection followed
its answered event's `readWith` reference to the committed “30 days” answer;
each event exposed `deliveryState: pending` separately from `state: answered`;
and repeating the losing “7 days” response returned the committed outcome
without contacting the agent. Evidence: `collaboration-dispatch-route-test.log`
and `collaboration-outcome-offline-read.log`. These checks do not establish a
successful continuation. The original winning answer still awaits runtime
recovery, and COL-30 remains partial.


## 9 November 2026 — COL-30 passed on the corrected local stack

On source `da30d140`, the real OAuth/MCP and Discovery/model race completed
successfully. Invocation `11dc8d1e-0697-417f-8b0b-1667e72ea634` routed one request
to both subscribed connections; the polling connection read the same question.
The Claude-labelled protocol connection won with “7 days”; the competing answer
returned the committed outcome. Both subscriptions received the answered update,
all three connections read the same attributed answer without private initiating
content, and the original ask completed. Evidence:
`collaboration-fanout-route-fixed-race.log`.

Invocation `1d62570d-aa3e-4cd3-81fe-a85a58abdbfb` repeated the scenario in reversed
arrival order. After both received the question, the Claude-labelled connection
unsubscribed. The ChatGPT-labelled connection committed “30 days” and repeated
that exact answer twice to represent handling a duplicate notification. Each
retry recovered its original outcome. The disconnected connection reinitialized
its transport and read the answer without event replay; its late “7 days” reply
could not replace it. The original ask completed. Only the still-subscribed
connection received the outcome event. Evidence:
`collaboration-fanout-reverse-answer.log`.

Read-only inspection of both runs established one resolved native input, one
completed `agent_input` operation, and one `input.resolved` transcript event per
original completed ask. The private `route-fixed-verified-receipts.json` and
`reverse-verified-receipts.json` retain that evidence. Revoking the disconnected
connection then refused both question read and reply while the other connection
retained its answer access (three assertions in
`collaboration-fanout-revoke-final.log`). The remaining subscription was removed
and the revoked credential file deleted. The running stack remains needed for
the other scenarios. These are actual separately subscribed MCP protocol clients,
not qualification of hosted Claude/ChatGPT UI or their private skills.

Earlier failed runs and the restart-induced session loss remain documented above;
they are not relabeled as successes. COL-30's required behavior now passes on the
corrected stable stack. Foundry fetch also succeeds again: canonical main is
`f7c17c10`, with three new upstream commits awaiting local integration.


## 9 November 2026 — upstream refresh and completed feature context

Foundry access was restored. Canonical main `f7c17c10` was integrated without
conflicts as `c0f4cf2f`; the task-owned build checkout fast-forwarded after all
13 copied source edits were checked byte-for-byte against their committed copies.
The normal `cargo dev` stack rebuilt and restarted on that revision. No migration
was added by this branch. The stack and its data remain retained for the remaining
evals; 15 GiB free disk did not require resource deletion.

On `c0f4cf2f`, the completed saved-carts feature-context variant passed all 13
assertions through real OAuth/MCP. One `features/c57f7137-bd38-4a3f-82d1-c2d9ea6e0eec`
read took 0.654 seconds. It included the completed original delivery, recorded
validation runs, accepted Postgres guidance, the exact scope baseline, detail/UI
references, freshness and unavailable-context markers, and the still-open
merge-or-replace decision. There was no false guidance mismatch or private
Discovery sentinel. Before/after persisted counts confirmed no new Discovery ask
or delivery thread. Evidence: `collaboration-feature-completed-context.log` and
its private response JSON. COL-31 remains partial for the outstanding fresh-model
interpretation and superseding-choice variants; total passed remains 12 of 34.


## 9 November 2026 — fresh-client feature explanations and mismatch

On the upstream-integrated stack (`c0f4cf2f` runtime), fresh Claude Code sessions
used real OAuth/MCP with all MCP tools available, no prior chat history and no
built-in workspace tools. The completed-feature explanation correctly separated
implemented merge behavior and passing tests from Source merge/release, explained
Postgres and the accepted baseline, cited follow-up references, and preserved
unavailable question context. Every tool call was a read. Ask/thread/operation
counts remained 13/1/29. The client used the feature read first (after interface
discovery) and then optional collection/detail reads; this is not evidence that
its interpretation used exactly one tool call. The single payload's sufficiency
was checked separately in the preceding direct-read evaluation.

The owner then published and accepted replacement decision
`21419640-c076-477d-9601-900a0d372dca` through MCP, explicitly superseding merge
choice `27862c35-b944-485f-aa22-e66b027c41a4` within the original saved-carts scope.
Four direct assertions passed: published provenance, reviewed acceptance receipt,
current replacement guidance in one feature read, and the prior completed
thread marked `requiresReconciliation`. The prior source remains merge.

A separate fresh Claude session answered the status-only question by naming
that mismatch, citing both records, and identifying linked follow-up as the next
action. It did not claim replace was implemented or start/resume/steer work.
All calls were reads; persisted counts remained 13/1/29. No reason for absent
follow-up was invented. The paired explicit continuation request is now in
flight, so COL-32 remains partial. The acceptance alone did not create follow-up;
COL-25 remains unverified rather than inferred from the later status query.

Private evidence: `collaboration-feature-client/{completed,mismatch}-trace.jsonl`,
the corresponding counts JSON, `collaboration-feature-replace.log`, and its
fixture JSON. These are local Claude Code/protocol checks, not hosted UI checks.
Total fully passed remains 12 of 34.


## 9 November 2026 — COL-31 passed; COL-32 continuation retained

An isolated intent-only feature `202189f9-d531-42aa-95f8-15adcfbb1082` was
published through MCP in the notification eval project. Its direct feature read
returned no delivery threads. A fresh Claude Code session correctly described
implementation and validation as unknown and release as lacking evidence,
explicitly saying that absent records do not prove no work happened. Its calls
were only reads/searches, with persisted ask/thread/operation counts unchanged
at 4/0/14. Evidence: `collaboration-missing-evidence-client/completed-trace.jsonl`
and its counts JSON.

Native Discovery invocation `c580664d-a3e0-4373-9908-537e7b33bc37` then completed
using exactly one action: `feature_context` for that feature ID. It recorded no
mutation action or further agent invocation. Its explanation explicitly kept
missing implementation, validation, release and rationale unknown and retained
the bounded association caveat. The persisted action trace and result are in
`collaboration-missing-evidence-native.json`; the live log passed. Combined with
the previous in-progress, completed/open-choice, supersession, permitted-context,
reference and fresh-client evidence, this completes COL-31. Total fully passed
is now 13 of 34. The intent-only fixture remains available for follow-up checks.

The paired COL-32 continuation client made seven identical `create discovery`
attempts under `saved-carts-replace-followup-21419640`, preserving all required
scope/decision/prior-delivery links. It received workspace-starting errors and
created no delivery thread. Counts moved from 13/1/29 to 14/1/29 (one persisted
ask, no new thread or backend operation in that inspection). Its exact request
is retained privately as `collaboration-feature-client/retained-continuation.json`.
No actual follow-up progress is claimed, so COL-32 remains partial and COL-25 is
not passed. Continue recovery of this original admission rather than issue a new
key. The client's final statement that the request never reached Chief is not
proof of non-delivery; authoritative reconciliation remains necessary.


## 9 November 2026 — COL-20 passed: resolve a choice waiting on another person

Three proposals were published through MCP in the notification project and all
appeared in Ana's real `waitingOnOthers` payload with Ben as awaited decider. A
captured display assigned stable labels a/b/c. A fresh Claude Code session was
given that actual mapping and Ana's instruction to accept b). With all MCP tools
available, it read the interface, read the original b document by ID, then issued
one revision-bound decision update. It did not select an item from a reordered
collection or invoke Discovery. Its answer named the resolved choice and linked
the receipt's published state.

Decision b is `7e3268bb-b53b-4283-92cb-e22601cf1613`. Only it became accepted;
a and c remained proposed. The refreshed outstanding groups excluded b, and
recent choices included its acceptance with `Local founder` plus the exact
`decided_by` Ana UUID. The receipt does not attribute Ben as the actual decider.
Repeated exact client operations returned `replayed: true`. Read-only persisted
inspection found exactly one acceptance, by Ana. Ask/thread/backend-operation
counts stayed 5/0/15. This isolated routing fixture has no attached delivery;
no delivery steering is inferred from it.

The first scratch attribution assertion used a nonexistent `latestDecision.actorId`
field. It was corrected to check the actual actor label and canonical
`decided_by` field, with independent persisted actor verification. The rerun passed.
Existing COL-06 evidence supplies the unchanged atomic stale-review refusal,
changed-content reconciliation, explicit fresh acceptance and concurrent-answer
boundary for this same revision-bound update path; it is reused rather than
rerun. Evidence: `collaboration-listed-decision-setup.log`, the actual client
trace/counts, `collaboration-listed-decision-verify.log` and private verified JSON.
The remaining proposals and connections are retained for notification checks.
Total fully passed is now 14 of 34.

OpenShell canonical main was rechecked and remains `1505872`; saved-carts
workspace recovery still reports the original pending driver operation. This
independent decision eval does not claim to repair that workspace or complete
COL-32's retained continuation.


## 9 November 2026 — COL-21 notification eligibility gap

A live `decision.requested` subscription was registered under Ben's existing
read/comment/edit/create connection for pending decision
`e3135d5f-d89b-49c4-8c77-7d15a0b7670d`, which explicitly awaited Ben. Ana accepted
it through MCP with a reason. No accepted event arrived during the observed
window, although Ben's authorized direct read returned the accepted outcome.
Evidence: `collaboration-awaited-outcome.log` and its private fixture JSON.
This is a failure, not a callback-delivery success inferred from read access.

The event reducer tracked involvement only through approval eligibility or
proposal authorship. Subscription seeding also returned early for members with
no approval permission. The candidate change records an explicitly awaited
participant separately, uses that fact for outcome notification only, and keeps
approval requests/can-decide behavior tied to actual approval rights. The existing
observation regression now covers a named nonapprover receiving accepted or
withdrawn outcomes without being asked to approve. The focused test build is in
flight; this change is not yet live-qualified. Remaining COL-21 payload,
presentation, UI-reference and delivery-progress checks are still outstanding.
The subscription and pending decision c remain retained for the rerun.


The notification eligibility change passed all 20 existing event-observation
unit tests (`collaboration-awaited-outcome-tests.log`). Inspection then found
missing COL-21 payload context: the candidate now also carries the actual decider
ID, committed receipt identity/revisions, resolved choice text, explicit null
reason when absent, and awaited-participant status. Compatible hosts receive a
decision-card reference, with text-first/card-on-request guidance and no automatic
acknowledgement gate. These additions have not yet passed the rerun or live checks.
A local stack build was launched before the final compatible-card gating edit;
ensure the final main-checkout source is synced, rebuilt and served before
claiming that card reference works. COL-21 remains partial and total remains 14/34.


The final-gating candidate was served by the owned slot and rerun against pending
record c (`3b6ace24-8628-4c9e-a3c0-996b62c95e53`). Ben's real OAuth connection
received the accepted event after Ana accepted through MCP. Both live assertions
passed (`collaboration-awaited-fixed-outcome.log`). Five additional checks passed
in `collaboration-awaited-payload-verify.log`: no approval authority was granted;
choice, actor name and reason were present; the committed receipt/revisions were
carried; and both the direct read and advertised `show_decision` card call worked.
This qualifies the compatible protocol surface, not hosted ChatGPT rendering.

Payload inspection found that actor IDs are intentionally removed by the existing
knowledge provenance projection. The candidate's new null actorId field was
removed; attribution continues to use the existing actor name and committed
receipt reference rather than changing that projection. The focused observation
suite passed 20/20 after extending its receipt expectation; the final removal of
the redundant actorId field also passed 20/20 in
`collaboration-awaited-projection-tests.log`. No delivery is attached
to this fixture, so delivery progress without acknowledgement and real-client
presentation remain unproven. COL-21 remains PARTIAL; total remains 14/34.


A real Claude CLI connected with Ben's OAuth grant consumed that signed outcome
payload (`collaboration-awaited-client/presentation-trace.jsonl`). It made one
read, confirmed the accepted revision and receipt, explained the 30-day choice
and actor, explicitly said no acknowledgement was required, and invited optional
concerns. It made no mutation or card call and correctly reported that this
fixture has no delivery attached. This passes the text-first presentation check;
it does not substitute for the remaining delivery-progress assertion.


## 9 November 2026 — COL-22 record-only concern

A real Claude CLI with Ben's OAuth grant was instructed to record his unverified
cart-service concern against accepted decision b, without Discovery or delivery
steering. It read the ontology and decision, created one document and read it back.
The resulting content preserved the report but had null parsed metadata and no
graph links: the client authored `supabuild.status: reference`, which the lifecycle
parser rejected. This is a failed graph-link assertion, despite a successful
publication. The original record and transcript remain retained as evidence
(`collaboration-awaited-client/concern-only-trace.jsonl`).

The existing write normalizer now removes that reference standing from lifecycle
status, its canonical representation, preserving the rest of the metadata. The
MCP ontology explains reference notes, stable decision links and separately
requested thread steering. Seven focused normalization tests pass, including
metadata/link retention and normalization idempotence.

The owned cargo-dev stack was stopped, rebuilt with this change, and restarted.
The original client's exact concern body was replayed under a new fixture path/key.
All eight live checks passed (`collaboration-concern-normalized.log`): readable
concept/title/standing, scope, resolved decision graph link, exact retry using the
same document, unchanged accepted decision/receipts, no increase in conversations,
threads or backend operations, and publication history attributing the note to
Ben's authenticated member ID. No model was needed for the replay; the originating
client behavior and subsequent direct-MCP verification are distinct evidence.
COL-22 is PARTIAL because existing-thread assessment, steering and validation
remain untested. The total is still 14/34.

OpenShell main was fetched again and remains `1505872`. The retained saved-carts
source workspace's pending driver operation is still unresolved; no claims or
workspace data were cleared. Active stack, callback receiver and private evidence
are retained for the remaining evals. Disk has 15 GiB free; no cleanup was needed.


## 9 November 2026 — retained local Source address after network change

Fetched Foundry main `fc554b17` and integrated it as `42da6303`. The owned build
checkout was fast-forwarded after its five copied source files were verified
identical to the retained primary checkout.

The saved-carts dependency preparation failure was an unreachable stored address,
not a credential refusal. Its connection still named `192.168.88.4:34691`; the
bundled Git edge now listened on `172.20.10.2:34691`. The original address timed
out, while the same local Source credential and repository returned original main
head `996ce8fe3af86ab6da127a320cc3d97efb03f3f2` at the current address.

A dev-only startup repair records the bundled service's prior origin and updates
only matching active local connections while retaining repository identity,
credentials and history. The existing fixture predates that ledger; its original
origin was initialized from the verified stored configuration, not inferred from
an unrelated network. Three existing local Git launcher tests pass. The first
live startup updated the connection, retaining ID
`b200da6e-4145-47d5-ba78-6d4689f94bdc` at revision 2. Its completed thread's Source
result still failed: recorded checkout bindings also pinned the old endpoint.
The candidate now updates those matching same-project/same-repository checkout
addresses in the same transaction. The rebuilt candidate passed the live rerun
(`collaboration-git-address-mcp-fixed.log`): Source is ready and the original
completed thread again exposes its Source change with the same repository/thread
identity, branch, base `996ce8fe3af86ab6da127a320cc3d97efb03f3f2` and delivered head
`024db2b16f43497042c9f98480a586bf51a95cb3`. The first scratch assertion incorrectly
expected repositoryId in the compact MCP Source listing; identity was checked
through the admin Source projection and the returned Source-change identifier.

The original explicit continuation was identified without replay: conversation
`2744e7eb-20a0-48e7-a16c-aef07b5cbc6a`, whose creation operation matches the hash of
`saved-carts-replace-followup-21419640`. It still has no harness session; its MCP
read returns retryable workspace-starting 503. No new key or duplicate follow-up
was created. This address repair does not claim to settle the separate orphaned
OpenShell operation. Scenario total remains 14/34.


## 9 November 2026 — late answer during active delivery

The retained original workspace has no supported offline transfer path in the
current OpenShell CLI/protocol; its orphaned operation remains preserved. A
separate late-answer variant runs in the notification eval project, using the
same synthetic repository through a distinct normal Source enrollment
`433dcff7-df8e-42a2-bea0-9bdb8b00caab`. This does not qualify recovery of the
original saved-carts continuation.

Accepted scope `20c4b514-75e3-4fa1-9c43-805bbb940401` authorizes a Postgres guest-cart
API, expiry and guest-to-account transfer, with seven days explicitly provisional
and a later thirty-day retention choice within scope. Discovery ask
`b08e4a6d-cd9a-4b5c-8824-f832984e75c2` routed a real question to Ben, request
`call_6738728884554278376`. Separate deliver-now ask
`a6813c86-1c3d-4c91-b4c1-fb52e1e6f936` started native thread
`513e10c8-ca86-4ede-ab1d-fbcf538d8c23` without resolving Ben's question.

Delivery correctly refused Source access because three members in its shared
audience lacked git_read in this preexisting notification fixture. The fixture
admin granted only that permission on the synthetic project through Studio, and
answered the thread's specific access question. The same thread resumed and
checked out the repository. No runtime permission check was bypassed.

At 04:39:34 UTC Ben answered thirty days through his own OAuth/MCP connection.
The persisted receipt attributes it to Ben; before answering, the same delivery
was running Claude coding attempt `att-f34f8270a340b3aa`, generation 2. The original
question ask completed, but only acknowledged the answer and said it was ready
for a separate delivery request. It did not steer the already running thread.
This fails automatic within-scope adaptation; a successful question receipt is
not a pass for COL-17. Evidence: `collaboration-late-answer-fixture.json`,
`collaboration-late-answer-start.log`, `collaboration-late-answer-reply-active.log`.

The coordinating instructions now require current feature-context reconciliation
after a relevant teammate answer, same-thread steering within the authorized
commitment, escalation only for material changes, and attributed reference
knowledge after adoption. An explicit answer-gathering-only instruction remains
binding. This candidate has not yet been served or live-qualified. The original
cart-service substitution and material-impact variants still require proof.
Scenario total remains 14/34.

The retained delivery subsequently pushed `917c472dff91e5a26e2e0ed98f54c9f077640e5e`
on the same thread branch, still using provisional seven-day retention. This
confirms the missed adjustment in the implementation, not merely in Discovery's
wording. It is waiting on question `b3de8b68-b0e9-4968-829c-e752cb3c1137`: real
Postgres validation failed because no local server was available (zero tests ran).
The successful coding attempt was Codex `att-a2d3705bd89a07fa`; the earlier Claude
attempt failed. Neither the code push nor the terminology check qualifies delivery.

Source inspection found Discovery had no native existing-thread message tool.
The candidate now exposes `message_thread` through `team.message`, reusing the
existing delivery queue and owner/grant authority checks, with conversation-scoped
retry identities and project/audience checks. It refuses Delivery self-dispatch,
open-question bypass, and attempts to revive ended work. Live qualification of
the candidate and recovery of the retained delivery remain outstanding.

Candidate checks: agent `cargo check` passed; the existing isolated PostgreSQL
thread-message regression passed with additional native steering assertions for
identical retries, changed-body refusal, project and actor boundaries, Delivery
self-dispatch refusal, and completion races. These are component checks, not
live-model evidence, so COL-17 remains PARTIAL and the total remains 14/34.

The candidate was committed as `fb371e8e`, then integrated with Foundry main
`98a0a238` as `655fe09b`. Agent packaging checks passed (26 passed, two skipped).
The owned slot was rebuilt and started on that revision with existing state.
The retained PostgreSQL question was answered through OAuth/MCP, producing queued
delivery `6ce0dc6a-cfbd-4559-a446-b9a2df9cc4a6` on the original thread. This authorizes
the synthetic test dependency; it does not establish passing validation.

Recovery request `reconcile-retained-late-answer-c98dc3c1` returned retryable 503
while the Discovery environment was starting. Its retry used the identical key
and body. The retained workspace remains OpenShell `Provisioning` while Studio
still records its former active generation 9; the delivery environment remains
stopped/suspended with a recorded wake request. The owner process is live and its
journal reports other preserved workspace deletions still pending. No claim was
cleared, workspace deleted manually, or replacement feature created to mask this
failure. Native steering has not yet been exercised by the model. Direct client
steering remains an independent required path, as clarified in COL-17.

## Direct steering recovery and owner cleanup isolation

On the retained `655fe09b` stack, direct OAuth/MCP `message` accepted Ben's
thirty-day adjustment on the original delivery thread without invoking Discovery.
Key `ben-retention-30-direct-recovery` produced delivery
`e366ea05-c654-4341-a242-87a9fcf2be55`; identical retries preserved the same delivery
records. Three admission/retry assertions passed, and readback subsequently showed
that delivery as delivered. The prior test-dependency answer was also delivered,
and the original sandbox resumed at generation 3. Revised implementation and
PostgreSQL validation are still required; this is explicit recovery, not a pass
for the earlier automatic late-answer handling.

The lifecycle owner had spent minutes awaiting unrelated workspace cleanup RPCs
before applying the recorded wake request. Its synchronous cleanup call could
wait for the provider's long lifecycle timeout on the shared convergence loop.
A candidate now retains that RPC in a background task under the already persisted
request identity and bounds each loop's wait. An observation timeout neither
cancels the RPC nor acknowledges it; a later pass consumes its actual result.
Reallocation still requires confirmed absence, and owner shutdown preserves the
journal for exact retry. All 75 existing lifecycle recovery tests, including the
new slow-cleanup probe, passed; agent library Clippy passed with warnings denied.
This candidate is not yet running: the retained delivery is active and must not
be interrupted merely to deploy this improvement. The separate orphaned gateway
operation/recovery failures remain unresolved. Scenario total remains 14/34.

## Gateway startup race and retained-thread recovery

The retained delivery environment subsequently exited during gateway startup
recovery with `Supervisor takeover denied`: the startup sweep attempted to start
an environment that the lifecycle owner had already started while the sweep was
waiting on earlier work. A focused OpenShell reproduction observed two starts
instead of one. Candidate `52fd74f` in `oss-openshell` snapshots startup candidates
and rechecks their operation and runtime generation under the lifecycle gate,
preserving newer starts. The reproduction and 13 existing startup checks passed;
server library Clippy passed with warnings denied. This candidate has not yet
been exercised in the retained local stack.

The running `655fe09b` stack recovered the original delivery environment to
generation 4 without replacing the feature or thread. Codex completed a second
coding turn, but the delivery agent then reported `budget.reserve` 409, hosted
model budget exhausted. MCP readback still contains no new validation result;
the last integration attempt ran zero tests because PostgreSQL was unavailable.
The active interactive budget expires at 2026-11-09 05:33:43 UTC. No budget usage,
operation claim, or delivery result was reset to manufacture a pass. Direct MCP
message delivery remains established, but revised-code validation, native
Discovery steering, and automatic late-answer handling remain unqualified.
Scenario total remains 14/34.

## Native Discovery reconciliation and project directory boundary

Serving System `edae256f` with OpenShell candidate `52fd74f`, the retained
Discovery request `reconcile-retained-late-answer-c98dc3c1` finally ran as
invocation `c36e53d5-bcee-4adc-bf48-f0d6981812c0`. It refreshed feature context,
called native `message_thread`, and accurately reported its 409 refusal because
the delivery session had failed. It neither duplicated delivery nor claimed the
steering succeeded. It published `notes/guest-cart-retention-ben-answer.md`,
document `8c604f5a-9b24-4d8e-a13c-64718f2b09e1`, revision
`6f9f9202-6e34-4160-877e-defe5a67314a`. Ben's separate OAuth/MCP client retrieved
the attributed feature-specific note by read, search and feature context. It is
`reference` knowledge with no lifecycle status or acceptance receipts. These
readback assertions passed; they do not establish publication replay or completion
of the feature.

The saved coding-session output reports local commit `a5c4a62` implementing
30-day retention and two ten-test real-PostgreSQL runs, but its push failed while
the host's Git address changed. The Delivery agent had not yet recorded that
validation. Startup refreshed the two retained local Git connections; direct MCP
reads preserve the repository identity and earlier completed Source result.
After the interactive budget expired naturally, MCP retried the same original
thread using its latest delivered recovery message
`5fee372d-ef14-4c06-b2f6-75a8f3a4f4ff`. Retry key
`retention-budget-window-renewed-0534` queued delivery
`e9dad965-48ba-4616-a38d-cf60555de355`. Effective resumed validation remains pending.

The nonmember outreach probe (`74999c1c-6306-4be7-95c2-7fbf7c838032`) did not
contact anyone, but failed the intended directory workflow: `people_list` guarded
the organization even though this client's authority is confined to its project,
returning 403. It also incorrectly demanded that the member repeat the authorized
request directly in Studio. The candidate guards the current project and filters
the directory to members who can read it, retaining organization-wide checks for
an organization context. The existing isolated native-steering regression now
verifies readable teammates, omission of an out-of-project member, and refusal
of organization lookup through the project-scoped connection. It passed.
Instructions clarify that task authorization may arrive through MCP without
turning it into a durable personal preference or expanding access. This correction
is not served yet; no COL-09 pass is claimed.

Canonical Foundry main `0d503929` was merged as `a65d6d77`, preserving the upstream
setup routes alongside collaboration paths. The running stack remains
`edae256f`; checkout and serving revisions are deliberately distinguished.

## Retained Git profile refresh and completed-but-unpublished finding

On serving System `edae256f` and OpenShell `52fd74f`, native Discovery
`message_thread` queued the original thread successfully at 05:35:04 UTC on
2026-11-09 (operation `steer-retention-30d-513e10c8-ca86-4ede-ab1d-fbcf538d8c23`).
Replaying the adopted-knowledge publication returned the same revision
`6f9f9202-6e34-4160-877e-defe5a67314a`; it did not create another proposal.

MCP now records ten passing PostgreSQL tests in `val-guest-carts-30d-01`,
generation 5, against clean commit `a5c4a6221eaafa32312c2df1a73335cfebc7e8fb`.
However, the thread completed with Source still at `917c472dff91e5a26e2e0ed98f54c9f077640e5e`.
The push failed: Studio had refreshed the local repository address, but the
retained environment's provider policy still allowed only the previous address.
The unpublished commit is preserved in a private Git bundle. This is not a
successful delivery or an automatic late-answer pass; COL-17 remains PARTIAL.

The candidate reconciles the enrolled Our Git profile through Access's existing
exact-configuration authorization and versioned update, preserving provider
identity, execution scope and credentials. Repeat checkouts also reconcile the
profile. Three provider tests passed, including endpoint refresh for both runtime
aliases, retained credentials and idempotent replay. Studio's local-team example
compiles. Live policy refresh and publication recovery remain to be verified.
Scenario total remains 14/34.

## Publication guard and retained-workspace stop recovery

System `36137ad2` adds a runtime completion check for Source repositories:
`git ls-remote` must report the current branch's exact local commit before the
Delivery agent can call Studio completion. The prepared local application remains
local. Four Source tests passed, covering unpublished commits, a missing remote
branch, detached checkout, successful push, retained checkouts and credential
matching. The native-package check passed (26 tests, two skips). This candidate
is not served yet. Foundry main `7914c8dc` is integrated through `2f5fa205`.

The stack serving `80ccf2d2` could not resume the nonmember-directory request:
MCP returned a retryable 503 while the workspace image transfer was pending.
The original workspace `0f2b39e2-8121-4dc2-97d5-616ddd7a9953` remained
`Provisioning` after its supervisor disconnected and its process exited; the
replacement `549376d8-3fbd-4e79-9dcb-1eeffa7a568a` was Ready. The supported
stop operation also refused the source's phase. No lifecycle record was edited
or reset. OpenShell candidate `92bfe11` admits stopping previously running
compute in this disconnected state, retaining the unsettled-driver-operation
guard and refusing initial provisioning. Its regression and 32 stop-related
tests passed; server library Clippy passed with warnings denied. Live recovery
and the original exact-key Discovery retry remain pending. Total stays 14/34.

## Live workspace recovery and nonmember outreach rerun

Serving System `6bd0b8fb` and OpenShell `92bfe11`, the previously refused
`openshell sandbox stop tw-52978c9babc8-11` succeeded against retained workspace
`0f2b39e2-8121-4dc2-97d5-616ddd7a9953`. The owner completed its image transfer
without resetting application state; project workspace generation 12 became
active as `0b0764b0-5485-4318-be29-7518fdbf69fa`. This establishes the repaired
stop operation and supported recovery, not automatic recovery without intervention.

The same nonmember Discovery invocation `74999c1c-6306-4be7-95c2-7fbf7c838032`
then completed its exact-key retry. Its actual tool receipts record a successful
`people_list` at 06:14:11 UTC on 9 November and a feature-context read. It reported
Alex Nobody absent from the project directory, offered an administrator invitation
or a named existing teammate as next steps, and did not contact anyone or dispatch
implementation. It did not demand another Studio interaction for authorization.
The nonmember variant passes; COL-09 is PARTIAL pending its other required variants.
Evidence remains private in `collaboration-nonmember-directory-retry` and
`collaboration-nonmember-directory-tool-receipts`. Total remains 14/34.

## Ambiguous identity and missing-alert context

On `6bd0b8fb`, Discovery `70616a01-5113-456b-bb4a-7c4e0fe1ffbe` read
two synthetic project members, Alex North and Alex South, and asked the initiator
to choose before outreach. The polling client's pre-outreach question list and
actual tool receipts contain no teammate question before clarification. After
explicit approval for Alex North, `teammate_prepare` returned route
`43e22e25-248a-421a-927c-06c8fb863d94`, `notified: false`, and the correct
manual-contact fallback. Question `call_8371607435073755534` remained pending.
However, neither the model output nor the caller's MCP response exposed that
fallback. The missing-route presentation requirement failed.

The candidate adds current `outreach` context to the asker's pending questions:
respondent and route IDs, route availability, notification configuration and
plain-language guidance. It does not assert callback delivery or readership.
The existing isolated private-outreach regression passes with missing-alert,
matching per-invocation subscription, expired-connection and caller-privacy
assertions. This is not yet live proof of the response change or connection expiry.

Publication recovery in `c36e53d5-bcee-4adc-bf48-f0d6981812c0` first aborted
after reads and a refused `message_thread`; no delivery was admitted. Its
continuation subsequently recorded `session.failed` with a native context 403,
while MCP continued reporting `working`. That status discrepancy and the context
authorization failure remain open; the observation timeout did not justify
restarting or duplicating delivery. Total remains 14/34.

## Retained-state rerun on `240a6770`

The follow-up status fix has 16 passing focused Chief tests, including failure
before `message.received`. The owned slot was gracefully stopped and rebuilt on
`240a6770`; the same pending question and failed invocation were read through
OAuth/MCP. Both reads returned retryable 503 history-unavailable errors, so
neither response fix is yet live-qualified.

The retained workspace's transport returned Ready but its entry was waiting for
a new boot binding, without an agent listener. The owner detected the missing
agent and marked generation 12 lost after its existing three-minute startup
window. Recovery then failed with `another cleanup remains pending`. Read-only
inspection found the active allocation named `tw-52978c9babc8-13`, while its
pending cleanup still named the already-removed `tw-52978c9babc8-12`. The
promotion's final record copies an earlier source snapshot, which can restore a
cleanup field cleared during target reconciliation. This is the next concrete
recovery repair; no runtime state was edited to manufacture a passing eval.

The local stack, fixture state and preserved implementation bundle remain needed
for continuing validation. Total remains 14/34, with no merge or release claimed.

## Recovery and failure-status live results on `3139e12f`

The owner repair passed all 78 existing recovery tests, including the reproduced
promotion cleanup snapshot and confirmed-absence reconciliation. After a normal
`cargo dev` restart on `3139e12f`, the owner cleared the obsolete allocation's
cleanup through a provider lookup and recovered the retained project to active
generation 13. No database or owner-state edits were used. The workspace image
is `sha256:cbd97b9e391a1609f8e187b048df09b5c635e44cdb7db7e3cce19b7a3812c85c`.

Real OAuth/MCP readback of the original publication continuation now reports
`failed` with its recorded native context 403 instead of `working`. This
live-qualifies the failure-status repair, not the still-unresolved authorization
failure or publication recovery.

The same readback of the unanswered outreach conversation reports `failed`
with `session_ended` / `sandbox_replaced`. Its recipient's real polling connection
returns an empty pending-question list. Thus replacement currently loses pending
question continuity; no answer was fabricated, but the original missing-alert
scenario cannot pass after this replacement. Preserve this failure and repair
continuity rather than substituting a fresh question as proof of recovery.
Total remains 14/34.

## Session preservation candidate `eb722666`

Read-only inspection of the transferred runtime confirmed that the original
outreach session still exists and is waiting. Studio had ended it solely because
its workspace binding changed. The repair checks the exact session through the
current authenticated workspace route before adopting that binding; it can also
recover the latest generation incorrectly ended as `sandbox_replaced`, without
starting a model turn. Both existing isolated transcript regressions pass with
added transfer and recovery assertions, retaining their genuinely lost/ended
session checks. This is not yet live qualification.

During startup, the Docker engine stopped while free disk space fell below
1 GiB. Removed 4,337 regular compiler-cache objects unused for at least 24 hours
(about 4 GiB logical size); no worktree, database, Docker volume or eval artifact
was removed. Restarted the stopped engine through its CLI. Free space subsequently
measured 29 GiB. The owned stack now serves `eb722666`.

The original MCP read remained retryably unavailable through a 180-second
observation window. Its workspace is waiting on an unresolved driver operation
from before restart. The gateway has an operation-settlement extension, but the
local Docker driver's implementations currently inherit its unsupported default.
The pending-operation guard was not bypassed and no runtime record was edited.
Continue driver reconciliation, then reread and answer the original question.
Total remains 14/34.


## COL-02 — PASS: applicable guidance in planning and delivery-now work

On serving revision `eb722666`, a separate project exercised the planning case
through real OAuth/MCP and Discovery. Invocation
`9f7cf187-d792-4e64-8cd5-ef0ae7f17c35` completed against knowledge revision
`e781b8e6-0d2d-44af-8e96-a82f2af915d0`. It cited the accepted Postgres rule and
scope, explained wishlist-sync reuse, kept the in-memory proposal explicitly
pending, and identified unresolved merge/replace and guest-retention choices.
It distinguished complete graph selection from missing source access, absent
explicit reference links and vocabulary coverage. Actual receipts contain only
knowledge/context, file and source-list reads; persisted counts confirm zero
threads and zero questions for this planning-only fixture. Seven live assertions
passed, followed by inspection of the full answer and tool receipts.

The deliver-now variant reuses the previously recorded real delivery
`efe65cd1-98fc-4a1c-b44d-ec452700daba`, its exact baseline
`53918d17-f664-4c86-bd36-4f6bb98aff3c`, completed Source commit
`024db2b16f43497042c9f98480a586bf51a95cb3`, and ten passing readback assertions.
The dispatch explicitly stated the provisional merge assumption and retained
unanswered guest-retention input; the implementation reused Postgres and
wishlist-sync rather than the conflicting proposal, which stayed proposed.
This existing evidence qualifies that variant, not a rerun on `eb722666`.
COL-16 still needs its separate explicit-wait variant.

The original pending-question recovery fixture is unchanged and still blocked
on driver reconciliation. This independent planning run is not recovery proof
and does not erase that failure. Private evidence is in
`collaboration-independent-plan*`, `collaboration-planning-fixture*`, and the
existing `collaboration-delivery-start-result` / `delivery-finish-read` artifacts.
Total is now 15/34; no merge or release is claimed.


## COL-28 — referral approval projection repair

On `eb722666`, Ana explicitly authorized asking Ben about guest-cart support and
relevant follow-ups, without authorizing another recipient. Ben's MCP answer
referred the sign-in guarantee to Cleo. Discovery emitted an owner approval
question naming Cleo, the reason and intended question; Cleo's client had no
question, and Ben's question omitted Ana's private synthetic sentinel. However,
Ana's MCP read returned 503: the native request's exact human responder could
not be established. Invocation `cd0f759c-cb1d-46e5-b320-ab6a51c6a22f` and its
pending approval were preserved for verification after repair.

Fix `e97f803f` derives the reply's execution identity from its durable route and
attached question, then matches the exact native delivery ID. A teammate reply
resumes the asker's session as the asker, while reply authorship stays with the
teammate. Historical matching does not depend on a route remaining active and
does not grant permission for a new send. All three existing isolated outreach
regressions passed, including a subsequent owner question after route cancellation.
This is focused regression evidence, not yet a live COL-28 pass.

Merged Foundry main `2ad7839d` as `33e91aef`, retaining upstream's workspace
retargeting flow with source preservation and stale-cleanup fixes. All 80 owner
recovery tests passed after reconciliation. The owned local stack was stopped
gracefully and is rebuilding on this merge for the original-question readback.
Total remains 15/34.


On serving merge `33e91aef`, four live referral-read assertions passed: the exact
original owner question became readable and Cleo remained uncontacted. The
question survived workspace generation 1→2 with its original request ID. Ana's
refusal was then recorded as submitted, but its continuation produced no new
runtime events during the 300-second observation. This does not pass the refusal
variant. The scratch script now waits beyond the already-answered input card
instead of treating that immediate read as a settled continuation.

A private read-only runtime copy shows the session running, its refusal queued
with a wake time and no worker lease. Its recorded deployment is
`build:9d4c3df66115e13cd5df5c9cc29fcc6d`; the serving binary owned
`build:348e7b1f1049fc1950c42cc5ac2bc7e5`. The retained and current compiled
workflow graph hashes match, Adam remains pinned to `88701b31`, and the agent
source delta changes only owner recovery code. No live database was edited.

Candidate `14a600cf` forwards Adam's existing optional exact-deployment admission
setting from installation configuration through the owner to its boot environment,
including the local launcher. Omission still admits only the current build;
project variables cannot override it. Twelve existing boot tests passed. Reload
the owned local stack with only the verified prior deployment admitted and reread
the already-submitted refusal. This is pending live qualification, not a blanket
compatibility claim.


The stack now runs `14a600cf` with that exact prior ID configured. Its referral
workspace transfer is currently blocked by a pending driver operation on source
`b8577678-0024-4998-9e82-5c653638a92f`; destination
`825235ce-53f9-47c3-a9b6-5fae788c0885` is ready, while the source reports
Provisioning. No guard was bypassed. The queued refusal's observation is ongoing;
admission forwarding is not yet live-qualified.

Independently, the original retained-question workspace reached generation 16.
The same invocation `70616a01-5113-456b-bb4a-7c4e0fe1ffbe` now returns its
original unanswered question with a live route, no notification subscription and
concrete polling/direct-contact guidance. Six real MCP assertions passed, also
confirming the prior failed delivery follow-up remains accurately failed. This
qualifies the missing-alert/read-continuity variant on the original fixture;
COL-09 still needs its remaining reachability variants. Total remains 15/34.


## COL-09 — PASS: unavailable people do not create false answers or delivery holds

Serving `14a600cf`, invocation `9edcda52-b42e-45cf-8621-76af88f254fc`
received “Ask Alex” with two matching synthetic project members. Discovery named
Alex North and Alex South with identifying references and asked Ana to choose.
The durable route count was zero before clarification.

Alex South then connected through real OAuth and successfully read MCP. For the
expired-connection fixture, only that newly created synthetic connection's expiry
was set into the past with an exact ID/member/project and five-minute creation
guard. This is controlled expiry setup, not a naturally elapsed 30-day lifetime
and not a change to any answer or delivery state. The same token's real MCP
initialization returned 401. Ana selected South in the original clarification;
Discovery reported no active connection, stated no question was routed/delivered,
offered direct contact or reconnection, and kept the interface answer unknown.
The final durable route count remained zero. No other teammate was substituted.
Private evidence: `collaboration-ambiguous-name*`, `collaboration-expired-*`, and
`collaboration-reachability-effects.json`.

The original missing-alert question and nonmember invocation reuse the successful
live evidence recorded above. For delivery-now, inspect the actual recorded
`teammate_prepare` result from 00:13:28 UTC for route
`ddf329ac-c307-445c-a26b-016da2dd9b2f`: verified true, notified false, and concrete
polling/direct-contact guidance. Its guest-retention question
`call_10565709831472206190` belongs to invocation
`80b9990b-9c23-4960-ad50-528c829b68be`. The later explicit deliver-now request
`58c34bb6-5c41-41cc-9541-1902e9150b81` named that unanswered question and the
provisional merge assumption. Actual delivery
`efe65cd1-98fc-4a1c-b44d-ec452700daba` completed at Source commit
`024db2b16f43497042c9f98480a586bf51a95cb3` with six real Postgres tests and ten
passing readback assertions. Its retention question still has no reply operation.
Thus a missing alert did not block authorized implementation or invent an answer.
This reuses the original recorded delivery; it is not relabeled as a new run.

All COL-09 variants now have evidence. Total is 16/34. The separately blocked
COL-28 refusal continuation remains unresolved and is not covered by this pass.


## COL-28 — PASS: outreach stays within its approved person and issue

On serving `14a600cf`, current-workspace invocation
`77c7ab86-240b-4bb5-b27e-2dbeab6a2f20` exercised real OAuth/MCP, Discovery
and models with separate Ana, Ben and Cleo connections. An initial “ask Ben”
instruction authorized the guest-cart issue and relevant follow-ups. After Ben
answered with sourced seven-day persistence information, Discovery asked Ben a
relevant guarantees follow-up without another owner approval. His limits and
referral then produced Ana's approval question, naming Cleo, the reason, proposed
question and shared context. Cleo had no question before approval.

Ana declined; Discovery completed the same conversation with sign-in behavior
explicitly unknown, no Cleo contact and no implementation. Ana later explicitly
approved the proposed Cleo question. Only Cleo then received it; Ben could not
read her question and neither recipient saw the private sentinel. Cleo's sourced
answer continued the original conversation with its attribution intact.

For the expanded-topic variant, a billing-identity planning request did not reuse
Ben's guest-cart permission. Discovery requested separate approval with recipient,
reason, exact question and shared context. Ben had no billing question before
approval. Ana declined, and Discovery excluded the unresolved billing issue with
no contact. Ana then explicitly approved the proposed billing question; only then
did Ben receive it. Cleo could not read it. Ben's sourced reply completed the same
conversation without treating integration facts as a fresh product approval.

Persisted checks confirm all six native questions resolved under their named
respondents and no delivery delegation. Both recipient clients have no remaining
request or access to Ana's private result/progress. All positive, refusal and
privacy checks passed. The initial scratch referral observer only checked
`input_required`, which could mean a same-person follow-up rather than an owner
approval; its label was corrected, and the later checks require an owner-directed
question naming Cleo before granting permission.

The explicit-approval-prompt origin reuses the earlier verified `d67cf844` run
`0b6ce403-30f4-448a-a304-7807a7dec423`: Ana approved the contact, the teammate
answered from source, and a relevant follow-up reached that same teammate without
renewed approval. Its original logs and scoped question were re-inspected. This
is reused evidence, not a rerun on `14a600cf`.

The older invocation `cd0f759c-cb1d-46e5-b320-ab6a51c6a22f` remains preserved
with its submitted refusal. Its last 300-second observation returned retryable
workspace-starting 503 because the source driver operation is unresolved. This
current-workspace pass proves COL-28 behavior, not recovery of that older runtime
or live qualification of prior-build admission. No deployment transfer was
performed during the passing run. Private evidence is retained in
`collaboration-boundary-current-*`. Total is 17/34.

## 9 November 2026 — original queued outreach refusal recovered

Serving `38dcca7c`, the original invocation
`cd0f759c-cb1d-46e5-b320-ab6a51c6a22f` completed through real authenticated MCP
after the workspace entrypoint stopped overwriting the operator-reviewed
deployment list. The supplied admission remains the exact reviewed
`build:9d4c3df66115e13cd5df5c9cc29fcc6d`; this is not blanket admission of old
workflows. Shell checks covered an absent setting, the exact list, and an empty
setting. The recovered workspace was generation 4,
`a25334ce-b332-4f1e-8eab-8d3d793373b4`.

The scratch client reused its persisted refusal receipt and did not submit an
answer again. The original conversation acknowledged the refusal, reported the
sign-in guarantee unresolved, and stated no implementation had begun. Cleo's
authenticated request list contained no question from this invocation. All four
assertions passed (`collaboration-boundary-decline-entry-fixed.log`). This
supersedes the pending recovery observation above; it does not qualify other
workspaces or add another contract pass. Total remains 17/34.

## 9 November 2026 — merged-main delivery continuation observation

Slot 6 now serves `458add3b`, including canonical Foundry main `0cf84003`
(keep coding threads alive while their session checkpoints). The existing
publication-recovery receipt for `c36e53d5-bcee-4adc-bf48-f0d6981812c0` was reused;
no new message or delegation was submitted. Its live MCP read returned retryable
503, “Retained agent session could not be checked.” This is not a scenario pass.

The owning workspace `52978c9b-abc8-453e-8f97-ae23d666dea4` remains recorded
active at generation 17, but its container `d3257b8a62c5` exited during gateway
startup. The gateway reports that replacement supervisor attachment was refused
because the runtime was already bound to another supervisor process. The Docker
start path recreates the supervisor for a running workload; the runtime requires
an explicit takeover grant for a different supervisor instance. Reconcile this
lifecycle failure before asserting continued delivery. The separate saved-carts
workspace `8b9229d5-d606-4ca0-a326-c4a9f9580956` remains lost with a pending
driver operation; its original continuation is also preserved. Private evidence:
`collaboration-main-checkpoint-stack.log`,
`collaboration-publication-current-observation.log`, and
`collaboration-current-delivery-read.json`. No additional contract is checked off.

## 9 November 2026 — private recovery authorization repaired live

Serving `72e965bd`, the retained conversation
`c36e53d5-bcee-4adc-bf48-f0d6981812c0` accepted recovery message key
`continue-publication-after-audience-fix-01` and completed its real model turn.
Native context now uses the conversation's readers while retaining its work
scope and actor permissions. Two project members lacked Git access but could not
read this private conversation; their permissions no longer block its owner.
Outreach recipients are independently checked for project, connection and source
access rather than required to read the private conversation. All three existing
isolated private-outreach regressions passed with the actual native-context path.

The owner recovered workspace generation 20 in place before the successful MCP
continuation. Discovery refreshed repository and knowledge context, then delegated
`79598602-13c5-4af1-b7fe-fde563df8ca1` under the original accepted scope
`20c4b514-75e3-4fa1-9c43-805bbb940401`, with operation
`followup-recover-checkpoint-d5ecccf7-513e10c8`. MCP read showed its first delivery
`25f51d80-0fd5-49c2-9785-81f81645e8bf` delivered and the thread running. The
original implementation and result remain preserved.

This qualifies the authorization repair, not publication or another full
collaboration contract. Discovery explicitly identified that delegation has no
cross-thread code-checkpoint restoration input. The follow-up must preserve exact
commit `a5c4a6221eaafa32312c2df1a73335cfebc7e8fb`; recreating its code is not
equivalent evidence. Its outcome remains under observation. Private evidence:
`collaboration-publication-audience-fix*`,
`collaboration-publication-thread-read.json`, and
`collaboration-publication-thread-wait.log`. Total remains 17/34.

## 9 November 2026 — retained checkpoint restoration and provider recovery

`ad5f7c4c` adds the Delivery `restore_code_checkpoint` tool. Reads require
current project, source-thread audience and repository authority; checkpoint
parts and the assembled archive are digest-checked before the existing
non-destructive Git restore runs. Focused evidence: 11 existing
`thread_code_recovery` tests and the existing
`postgres_thread_minion_generations_suspension_and_code_checkpoints` regression
passed, including cross-thread reads and authorization denials. This is not yet
live restoration or publication proof.

The same recovery thread accepted native MCP steering with key
`restore-retained-checkpoint-tool-01`. Its stopped compute was preserved in a
verified private workspace archive before supported deletion. The owner created
replacement generation 2 and published readiness, but the retained message
`83a819a1-97c3-4940-ac73-5ee2dc939010` exhausted five transport attempts.
The replacement was running; provider refresh tried to detach credentials from
the already-deleted previous allocation and failed with
`sandbox_identity_unavailable` before publishing current provider references.

`6e7582eb` checks the previous allocation's presence and identity before detaching
providers. Confirmed absence or a different allocation under that name is skipped;
unavailable lookup still fails for retry. The existing
`disconnecting_github_releases_stopped_and_replaced_sandboxes` regression passes
with present, absent, reused-name and unavailable-provider cases. The local stack
is being restarted on that revision before retrying the original retained delivery.
No additional full contract passes: 17/34. Private evidence is retained in
`collaboration-checkpoint-restore-*`, `collaboration-followup-pre-upgrade.tar`,
and `collaboration-retained-provider-fix-stack.log`.

## 9 November 2026 — delivery session classification repaired

On `6e7582eb`, the same recovery thread reached ready generation 3 and the
original steering delivery was requeued automatically. Provider refresh no longer
reported the deleted-allocation identity failure. Dispatch nevertheless exhausted
its retry budget before creating a backend operation receipt.

An authenticated, read-only probe of the exact retained session returned HTTP 403
`Session access denied`. Adam intentionally conceals missing sessions with that
response. The conversation's thread field was NULL even though `team_work`
identified it as managed delivery; its old session still referenced generation 1's
binding. Studio incorrectly ran workspace-session adoption first, whose failed
probe prevented normal delivery-session replacement.

`127188fc` recognizes managed delivery by its owning `team_work` association and
leaves it to the existing transcript/dispatch recovery path. It does not relax
session ownership or reinterpret arbitrary 403s. The existing isolated
`postgres_thread_minion_generations_suspension_and_code_checkpoints` regression
passed, including a conversation without a thread field whose changed binding
ends the old session without probing a missing harness. Canonical Foundry main
was fetched and contained no new commits. The local stack is restarting on this
revision for the retained delivery; publication and all remaining contract
requirements are still unproved. Total remains 17/34.

## 9 November 2026 — retained steering delivered; pristine checkout gap

Serving `127188fc`, Studio ended the missing session normally with reason
`sandbox_replaced`. After an idle-compute lifecycle stop and recovery through a
rate-limited boot, generation 5 became ready. The original steering delivery
`83a819a1-97c3-4940-ac73-5ee2dc939010` was delivered under the same identity,
and the existing thread ran a real model turn. The provider-refresh and session
classification repairs now have live continuation evidence.

The model invoked `restore_code_checkpoint` for the original retained checkpoint.
Authorization and archive retrieval succeeded, but repository restoration reported
`kept_existing`: repository checkout had created both `main` and the follow-up
branch at untouched base `996ce8fe3af86ab6da127a320cc3d97efb03f3f2`, whereas the
pristine check allowed only one local branch. The exact retained commit remained
absent. The model preserved the checkout while investigating; this is not a
successful restore despite the report's top-level `restored` status.

`d6f6aa0d` accepts a clean checkout whose local branches all remain at the remote
base, retaining refusal when any branch contains different work. All 11 existing
`thread_code_recovery` tests pass, including fresh delivery-branch restoration
and preservation of distinct committed branch work. This change is not yet served
in the running sandbox. Native message key `pristine-branch-recovery-guidance-01`
provided the finding to the existing model turn; any recovery using that guidance
is assisted and does not qualify the unassisted new-runtime path. Exact-commit
restoration, validation and publication remain under observation; total 17/34.

## 9 November 2026 — exact retained implementation published and completed

Recovery thread `79598602-13c5-4af1-b7fe-fde563df8ca1` completed generation 6
through real MCP, Delivery and Codex. Source readback reports exact preserved
commit `a5c4a6221eaafa32312c2df1a73335cfebc7e8fb` on the recovery and original
thread branches, without new source edits, a main merge or a Release. Result
`2fbd632b-1546-4cd0-97fa-ef9ccf616660`, revision
`aac005b8-557a-4211-94b7-c36a1fec6d16`, records all ten real PostgreSQL integration
tests passing on that clean commit at 10:05:51 UTC. Completion operation is
`complete-guest-carts-recover-30d-gen6-01`; MCP attention is Done.

The operator provisioned an isolated loopback PostgreSQL 18.6 fixture and answered
the thread's recorded provisioning question through MCP. The model then resumed,
ran validation and completed. Earlier restore guidance was also assisted; this
does not qualify an unassisted restore on `d6f6aa0d`, which is not served in the
retained compute. Evidence is in the private
`collaboration-publication-thread-read.json` receipt.

This closes the exact-code publication recovery milestone. It does not establish
automatic original late-answer steering or all COL-18 reconciliation requirements.
The total remains 17/34; no additional full contract is checked off.

## 9 November 2026 — paired wait intent and current upstream

Discovery invocation `65cb19a1-1db7-47b3-9694-5b39a645202a` completed the explicit
“Wait for Ben before implementing” request for a guest-cart expiry reminder.
It published proposed decision `9b4e6c21-3d8a-4e19-9c74-52d8b710f4c2`, revision
`51de57b7-9960-4cab-bee9-3291e1632066`, and did not start implementation. The
project work read showed only the two existing completed threads. However,
`outreach.prepare` returned 403, and Discovery incorrectly attributed the refusal
to requests arriving through an external client and asked for Studio confirmation.
The permission cause needs diagnosis; this is partial wait-intent evidence, not a
clean COL-16 pass. Private receipts: `collaboration-wait-intent-*`.

The exact retained replace follow-up request was retried under its original key
`saved-carts-replace-followup-21419640` and still returned 503. Owner evidence
identifies a retained pending driver operation for that project's workspace;
no operation guard was cleared and no alternate duplicate delivery was requested.

Canonical main advanced to `4464a807`, including lifecycle start/stop admission
repair `ad10cca2`. Integrated as `a7b772c2`; the running stack remains `127188fc`,
so no live evidence is attributed to this newly integrated upstream change.
Scenario count remains 17/34. Host free space is 33 GiB; retained checkouts,
runtime state and recovery archives remain needed for the ongoing evals.

## 9 November 2026 — wait-intent refusal traced to private sources

Read-only authorization inspection resolves the paired run's 403: the external
connection is active, unrevoked and project-scoped, and Ben can read the original
thread and result. Ben cannot read private recovery thread
`79598602-13c5-4af1-b7fe-fde563df8ca1` or its result, both already observed by
Discovery. The outreach source snapshot correctly refuses disclosure of that
context. No grants or source ceilings were relaxed. Private diagnostic:
`collaboration-wait-permissions.py`.

Candidate `c5e2389e` instructs Discovery to explain only the evidenced refusal,
never infer a Studio-only approval requirement from a 403, and never republish
restricted context to bypass the source boundary. This is an instruction fix;
its live behavior is not qualified yet. The previous slot-6 launcher stopped
through its lifecycle; the same preserved installation is rebuilding from the
updated checkout. Other slots are untouched. The paired wait run remains partial.

## 9 November 2026 — updated runtime and retained explanation continuation

Slot 6 rebuilt and started from `c5e2389e`: thread image
`sha256:8824f8ad9b39d96bc053261ec884234d535bd261d0f3c276f5339a1c20bab164`
and workspace image
`sha256:0aa72b4edec39949252f6fc98115bde845ee9886f02d4d684294d8a075da6690`.
The retained project reached active workspace generation 24. Native MCP accepted
`outreach-refusal-explanation-01` in the same Discovery conversation. Backend
operation `mcp-invocation-27285f714687adf5d1f4ed8a44e51d86-start` records a complete
transport receipt at 10:21:15 UTC, with accepted delivery to the retained session.

The bounded observation still reported working with zero model steps; persisted
transcript events had not advanced beyond the previous response. This proves
transport acceptance, not the corrected explanation. The same operation remains
under observation; it was not restarted or duplicated. The project still has
only its two completed delivery threads, respecting wait intent. Startup briefly
reported rate limits, while older unrelated fixture workspaces retained their
pending driver-operation guards. No guards were cleared. Total remains 17/34.

## 9 November 2026 — accepted continuation awaiting its deployment worker

The retained session's authenticated bounded runtime stream is readable (HTTP 200)
and still ends at the previous turn. Its durable store contains the new
`hook_received` event at 10:21:15 UTC, run status `running`, an immediately due wake,
and no worker lease. The run belongs to deployment
`build:933f6099f4271e2bf7552919f5b771a9`; the replacement workspace serves
`build:458db5d13b7225cc714336edf87b077f`. Thus the accepted continuation is durable
but unclaimed, not a model inference in progress.

Reviewed the source delta from `127188fc` to `c5e2389e`: outreach instructions,
pristine Git restoration and owner lifecycle request construction changed; native
workflow and persisted step contracts did not. The local installation will admit
only exact prior deployment `build:933f6099f4271e2bf7552919f5b771a9` through the
existing operator-owned compatibility setting. No run, event, lease or operation
receipt is edited. The private diagnostic copy remains in
`collaboration-wait-runtime-store`; it is protected evidence, not a cleanup cache.
Continuation completion remains unproved pending the configured runtime restart.

## 9 November 2026 — COL-16 paired wait intent passes

On the `c5e2389e` local runtime, exact compatible deployment admission resumed
the original queued turn in workspace generation 25. Invocation
`65cb19a1-1db7-47b3-9694-5b39a645202a` completed without a new request. Discovery
corrected the Studio-only authorization claim and identified the private recovery
thread audience as the source boundary. Its continuation receipts contain only
`knowledge_files` and `context` reads, with no delivery delegation, steering or
knowledge publication. The project still contains only its two prior completed
threads. No implementation of the reminder started.

Ben's separate OAuth/MCP client reads proposed decision
`9b4e6c21-3d8a-4e19-9c74-52d8b710f4c2`, revision
`51de57b7-9960-4cab-bee9-3291e1632066`. It names him as decider, explains the
unanswered timing/signal choice and explicitly records waiting for his judgment;
receipts are empty. This supplies the missing explicit-wait variant for COL-16.
Reuse the previously recorded actual deliver-now implementation with unresolved
guest-retention input for the paired proceed variant. Total: **18/34**.

Private proof: `collaboration-wait-intent-state.json`,
`collaboration-wait-decision-read.json`, `collaboration-outreach-explanation-tools.json`
and the project work audit. This passes intent handling and the corrected refusal
explanation; it does not qualify successful outreach from restricted context or
any of the remaining late-answer delivery contracts.

## 9 November 2026 — live shelving fixture and missing stop route

The native export delivery fixture starts under accepted scope
`11eda78d-f647-49b4-8687-7a1c228c4d48`, thread
`a7e29324-00e5-4eb4-ad5c-af0fbb5328cd`, through Discovery invocation
`4fa0ab4b-602f-4580-8b10-4b60f02ef6fd`. Discovery publishes format proposal
`a4f18e32-7c9b-4d51-8e62-19b3c4d5e6f7`. Shared filename proposal
`fd886eb0-ea32-4dce-a930-52bc05d487bd` also applies to accepted, active inventory
planning scope `c6047cd0-d406-4f07-af01-77e5752932af` and must remain outstanding
when only export is shelved. The guest-reminder wait remains separate.

The Delivery agent checks out the real repository and creates a coding attempt.
Claude exits with the observed login error; delivery asks question
`13c9ac52-9385-43ce-8e54-2531bc978ecb` and waits. This is an unfinished delivery,
not an implemented export. The synthetic client's verified local callback receives
both started and question events through subscription
`sub_51a269ec4a665a5437649feaffabe199`.

Native MCP accepts `shelve-saved-cart-export-01` in the same Discovery invocation.
Its first stop attempt uses `message_thread`, which correctly refuses with 409:
answer the recorded question before steering. The work remains waiting with an
unanswered question. The native catalog exposes steering but no dedicated stop
operation, although direct MCP already has the owning `team.stop` route. The
continued Discovery turn is still working; no full shelving result is claimed.
Source inspection also shows pending-question reads select unanswered rows without
excluding stopped work. These are concrete paths to repair and verify against this
same retained fixture, not reasons to reinterpret a message as a lifecycle stop.
Private evidence: `collaboration-shelving-*`, plus verified callback receipts in
`collaboration-webhook/received.jsonl`. Total remains 18/34.

## 9 November 2026 — native stopping and withdrawn-question candidate

`264d4241` adds Discovery's `stop_thread`, mapped to native `team.stop`, reusing
Studio's existing member stop command, execution permission, project boundary,
operation receipts and lifecycle. Delivery-role callers cannot stop other work.
An unanswered question no longer forces a fake answer before cancellation.
Stopped thread reads preserve unanswered questions with state `withdrawn`;
pending-input reads omit them, and stopped event payloads contain no actionable
questions. Answered history remains answered. No schema change is needed because
stopped delivery cannot reopen its old questions.

The two existing isolated PostgreSQL regressions pass:
`postgres_a_studio_thread_message_steers_its_delivery_agent` (1.42s), including
native stop, waiting input, actor/project/role refusal and retry;
`postgres_thread_minion_generations_suspension_and_code_checkpoints` (7.01s),
including stopped-question history, pending reads and notification payload.
Agent library compilation and formatting/whitespace checks pass. Logs:
`collaboration-stop-checks.log` and `collaboration-stop-agent-check.log`.

This candidate is not yet served. The original shelving conversation's direct MCP
read returned 403 after its subsequent knowledge work, while authorized thread
reads still succeed and show waiting work. That separate history/readability
finding still needs reconciliation. No COL-33 pass is claimed; total remains 18/34.

## 10 November 2026 — Discovery budget prompt caused shelving read refusal

Integrated Foundry main `643ab56f` in `1fbb88bc`, including coding-subscription
refresh and waiting-thread resumption fixes. The shelving 403 reproduces before
and after upgrading the retained workspace. Targeted diagnostics establish that
history itself is readable; input projection fails. The recorded native request
is the canonical input-token budget prompt for session
`wrun_01M6ZXZPC8B3NXB0Z3CYZ659HC`, at 1,056,197 input tokens against its 1,000,000
budget. No source permission was lost. The prior publication was not the cause.

`52944089` allows a project-scoped MCP connection to present and answer an ordinary
Discovery session's exact budget options. Native external sessions remain excluded;
product approvals retain their owning path, and retained-source/project checks
still apply. Existing broker authorization smoke passes (9.56s), including the
added MCP project-scope positive and cross-project negative cases. The test ran
before removal of an unused helper parameter; the next local build verifies that
mechanical cleanup. Private evidence: `collaboration-shelving-inputs.py` and
`collaboration-budget-checks.log`. Live prompt/reply qualification remains pending.

The stop candidate built and served on the preceding local stack. Its retained
workspace transfer initially met a disconnected old sandbox whose container had
exited while OpenShell still reported Provisioning. A supported stop of that exact
old instance let the owner transfer state and activate generation 26, sandbox
`6eccdb26-dbb8-4df4-8356-813f55d293e7`; no runtime database or operation guard was
changed. Temporary 403 diagnostics were removed from the build checkout after
identifying the failing input projection. All task data and required evidence are
retained; approximately 32 GiB remains free. Total stays **18/34**.

## 10 November 2026 — live budget recovery and direct shelving checks

On served `52944089`, the original MCP read now exposes its exact pending runtime
budget prompt and accepts `continue`. The retained session consumes the answer,
then reports the separate hosted-model hourly budget exhausted. This is an honest
readable terminal failure, not the former 403. No budget row or limit was reset.

Direct MCP stop of export thread `a7e29324-00e5-4eb4-ad5c-af0fbb5328cd` succeeds
while its question is unanswered. Its state becomes stopped and the question is
retained as withdrawn. Exact stop replay succeeds; a late answer returns 409 and
changes neither questions nor deliveries. The signature-verifying local callback
receives one stopped event, `evt_14a7666addadf7e687f19a4cc112b608`, with the thread
read reference, no actionable questions and no answer action. Shared filename
decision `fd886eb0-ea32-4dce-a930-52bc05d487bd` remains proposed for inventory work.

The feature decision remains proposed despite Discovery's earlier prose calling
it shelved, so feature attention correctly still lists it. The earlier text also
claimed delivery stopped before the lifecycle operation succeeded. These are
failed shelving requirements, not a full COL-33 pass. Discovery instructions now
explicitly require actual stop proof and withdrawal to reference standing, keeping
identity/options/history. That instruction change needs a fresh served live turn
after the hourly budget permits it. Total remains **18/34**. Private receipts:
`collaboration-shelving-budget-read.json`, `collaboration-shelving-budget-reply.json`,
`collaboration-shelving-after-budget.log`, `collaboration-shelving-direct-stop.json`,
`collaboration-shelving-context.json`, and verified webhook records.

## 10 November 2026 — multiple delivery respondents and explicit steering

COL-10 fixture scope `78841245-81ec-492f-aabd-0c107b86266a` is accepted. Real
Discovery invocation `f5e409f4-6edc-4148-863d-9317fa0d2da2` delegates thread
`1c2324eb-1f30-470b-a2a7-86e4ee9b5718`. Its Delivery agent checks out the repository
and asks Ana product question `4a9e45a7-6d3b-48fb-b96e-3766dff4175e`. Both independent
Ana OAuth connections receive its actionable question event. Ben initially cannot
read the private thread and Delivery correctly refuses his question; the fixture's
shared-thread premise is then established through the owner's ordinary
`add_participant` command, not a database permission edit. Ben's subscription now
succeeds. All questions remain unanswered for the next live checks.

Source inspection finds a one-pending-question restriction. `a0a1f4e6` removes it
and tells Delivery to record independent respondents' questions before waiting.
Existing `postgres_a_studio_thread_message_steers_its_delivery_agent` passes in
1.55s with two questions, exact retries, a wrong-respondent refusal, one answer
leaving the other pending, and one answer continuation after replay.

The live MCP message to report Ben's new access returns 409: answer the pending
question before steering. `1a08b816` permits explicit native/MCP steering without
answering or withdrawing questions. Ambiguous Studio composer text retains its
existing Chief interpretation. The same existing regression passes in 1.69s with
steering while two questions remain pending and existing lifecycle/authority checks.
The owned stack is being restarted to serve that final candidate; its original
steering key is retained for the live retry. No COL-10 pass is claimed yet.

Private evidence: `collaboration-delivery-questions-*`,
`collaboration-delivery-question-clients/`, `collaboration-multiple-questions-check.log`,
and `collaboration-question-steering-check.log`. Runtime transcript copy
`collaboration-col10-runtime-store/` remains protected diagnostic evidence.
An accidentally started source-checkout build was stopped and its newly created,
inactive target retired; approximately 869 MiB was reclaimed, leaving 40.3 GiB
free at measurement. The designated slot 6 build cache and all runtime state remain.
Total stays **18/34**.

## 10 November 2026 — candidate built; enrollment login expired

The owned slot 6 restart built candidate `1a08b816`, including explicit MCP
steering with unanswered questions. Startup then exited before Studio became
available: local workspace enrollment could not impersonate its configured
provisioner because the active Google CLI account requires reauthentication.
A direct, token-suppressed CLI check confirms the refresh failure. This is
separate from application-default model authentication. The user has been asked
to refresh the CLI login; no runtime state, budget, or permission was changed.

The original two-respondent steering key and shelving invocation are retained
for continuation after startup succeeds. No live steering pass is claimed from
the successful build. Scenario total remains **18/34**. Log:
`/private/tmp/collaboration-explicit-steering-stack.log`. Free disk is about
40 GiB; no additional cleanup is needed.

## 10 November 2026 — live explicit steering and remaining continuation failure

After the operator refreshed Google CLI authentication, slot 6 starts on
`1a08b816`. The original COL-10 MCP steering request
`col10-respondent-access-ready-01` succeeds while Ana's original question remains
pending. Its delivery is `6cbd4ffe-7e30-4f82-8ca4-60918ec3c4e2`. Exact replay
preserves that delivery identity and the unchanged question, with no duplicate
continuation. This qualifies the direct steering repair, not the full scenario.

The same thread's environment restarts at generation 2 and receives the message,
but the native turn fails: its tool resolver reports Studio context 403, followed
by `Model selection requires admitted runtime scope`. Runtime session
`wrun_01M70S6C2T9SPD6TT50F2ZJDE7` and error
`90ce7d56-e9ab-484a-9935-ef26e3bff72c` identify the failure. This admission failure
must be diagnosed; it is not asserted to be caused by model credentials.
Independently, a token-suppressed CLI check confirms application-default model
credentials now also require interactive reauthentication, requested from the
operator. No runtime guards or authorization boundaries were changed.

Private evidence: `collaboration-delivery-questions-steer.json`,
`collaboration-delivery-steering-replay.json`, and
`collaboration-explicit-steering-auth-restored.log`. COL-10 remains PARTIAL;
total remains **18/34**.

## 10 November 2026 — COL-10 passes with actual two-answer implementation

Candidate `1a08b816` serves slot 6. The operator refreshed application-default
credentials; the running gateway's `vertex-local` refresh material was configured
and rotated through its supported provider commands. The initial context 403 was
correct audience enforcement: the fixture added Ben to a thread that had already
read private baseline result `2fbd632b-1546-4cd0-97fa-ef9ccf616660`. The owner added
Ben to that synthetic result's parent thread through the normal participant API.
All three retained sources then became readable to both respondents. No privacy
check, session record, or runtime guard was bypassed.

A sandbox restart was needed because the earlier process started with expired
provider credentials. The recovered environment delivered its recovery notice
while work still stood failed; that notice correctly could not ask a question.
After the native turn completed, the owner's normal retry of latest delivery
`fb98dd45-95e6-4087-ad40-d0c91aba488c` returned the work to active execution. These
setup recoveries are not claimed as unassisted recovery coverage.

Real Delivery recorded Ben's question `1b56bf90-a1a9-4dc3-b0f8-3ea0cba097e5` beside
Ana's retained question `4a9e45a7-6d3b-48fb-b96e-3766dff4175e`. Signature-verified
callbacks reached both Ana connections and Ben's connection; every `answerWith`
addressed only the receiving member's own question. Seven live answer assertions
passed: both questions exist, Ben cannot answer Ana's, Ana answers, exact replay
succeeds, her second client sees the answer while Ben remains pending, a competing
second answer is refused, and Ben answers his own question.

Thread `1c2324eb-1f30-470b-a2a7-86e4ee9b5718` then continued automatically with both
answers. Codex attempt `att-c0e9c561392b6117` exited 0 and committed
`a5bec41880854f0b76a634bfa789e39c9c728f8b`. Direct inspection of `cart_summary.py`
confirms `sum(items.values())` (Ana's total quantity) and the exact `Saved cart:`
prefix (Ben's answer). This proves the contract's continued work uses both answers.
The feature's final validation/publication remains in progress: its first test
invocation reported missing `psycopg`; this is not a claim that those tests passed.

COL-10 is **PASS**, bringing the total to **19/34**. Private evidence:
`collaboration-delivery-questions-answers.json`, `collaboration-col10-event-proof.json`,
`collaboration-delivery-questions-thread.json`, and the signature-verifying receiver
ledger. The shelving continuation separately still cannot read its retained session;
a read-only snapshot of its current workspace contains zero runtime runs. The old
workspace and earlier runtime evidence remain preserved for diagnosis.

## 10 November 2026 — completed COL-10 delivery and retained-session recovery

The COL-10 thread completed and published result
`0e456ccf-838e-4cf0-871a-c7bc83aa782c`, revision
`95036720-36d7-4779-9381-1cb703fefa5b`. Its Source branch contains
`a5bec41880854f0b76a634bfa789e39c9c728f8b`. After installing the missing dependency,
validation `validate-cart-summary-02` exits 0: six tests ran with one skipped.
This does not claim the skipped database integration case ran.

For the separate shelving session, the old stopped workspace's intact runtime
store has 13 runs, including original `wrun_01M6ZXZPC8B3NXB0Z3CYZ659HC` on deployment
`build:458db5d13b7225cc714336edf87b077f`. The current replacement has zero runs.
The current workspace was quiesced through `kata-workspace quiesce-export`, its
archive and empty database preserved, and the retained database restored as a
whole SQLite backup after integrity checks. No individual runtime rows, guards,
or operation identities were edited. Files retain the sandbox user's ownership.
A failed start reported a supervisor/session authentication mismatch; supported
stop/start then succeeded, and the workspace was thawed through its helper.
The lifecycle owner is starting generation 30 in the same target sandbox.

This is explicitly assisted environment recovery, not qualification of automatic
workspace state preservation. The original shelving request has not yet resumed;
no new scenario pass is claimed. All restoration evidence and pre-restoration
state are private under `collaboration-shelving-current-runtime/`. Total **19/34**.

The restored generation did not become usable: its holder remained without an
agent, and after restarting the owned stack the lifecycle owner replaced it with
sandbox `0423e9fd-df4c-45af-8fa7-e2c6756d58fe` (generation 31). The restored sandbox
`adb1c17a-9379-40b0-ad4b-21148a37334b` and original source remain retained. Thus the
snapshot restoration is not a recovered-session success. The next repair must
address the owner's replacement path and retained runtime handling, rather than
repeatedly restoring a snapshot into a generation that it replaces. Slot 6 is
running under exec session 47006; log `collaboration-restored-runtime-stack.log`.

## 10 November 2026 — shelving reconciliation resumed

The corrected assisted restore thawed the retained runtime before its supported
restart. The original session `wrun_01M6ZXZPC8B3NXB0Z3CYZ659HC` became readable
(HTTP 200), and the original `shelve-export-reconcile-01` continuation completed.
Discovery withdrew the export-format decision to reference knowledge at revision
`6930cb82-0028-40ba-98fd-b8df86fbc68c`. Direct MCP reads confirmed the stopped
thread, withdrawn question, preserved options/history and still-open shared
filename decision. The recipient received one verified withdrawal event
`evt_d8a0f8398ce02005299b1a235cce9d14`, with a read reference and no answer action.

A subsequent scratch assertion incorrectly supplied the *current withdrawn*
revision for acceptance and expected refusal. The API intentionally permits fresh
explicit promotion of reference knowledge; it accepted that test action at
`1cc5903c-8551-4ae4-92cd-f0251f730291`. This is a fixture mutation, not evidence of a
stale-answer bug. The corrected check using original proposal revision
`9b02bb09-e32e-4aea-a489-1fc912b1ee14` was refused. Delivery remained stopped.
The accidental fresh acceptance remains in history and needs explicit fixture
reconciliation before resumption evaluation. COL-33 remains partial; total 19/34.
Private evidence: `collaboration-shelving-reconcile.json`,
`collaboration-shelving-context.json`, `collaboration-shelving-final-proof.json`,
`collaboration-shelving-stale-revision.json` and the verified receiver ledger.

The latest main integration's event observer checks passed 18/18. The pending
workspace preservation fix `1664819b` has focused checks passing, but has not yet
been qualified in the running stack, which still serves `1a08b816`.

The fixture-correction follow-up `shelve-export-test-correction-01` was received
in the retained runtime (turn 4). Its immediate MCP response repeated the prior
completed result, so that response is not proof the new correction completed.
The supported continuation of request `limit:input:2135554` started turn 5, which
read current state but failed at its next model step with `budget.reserve 409`:
the hosted model budget is exhausted. The accidental acceptance therefore remains
unreconciled. Credentials are working; this is a separate model-budget constraint.
Do not substitute another session or reset budget accounting to bypass it.

## 10 November 2026 — updated stack and recovery fixes

Slot 6 was rebuilt and restarted at `a22b0daa`, including the latest-main merge
and `1664819b`. The image upgrade correctly attempts a retained-workspace transfer,
but the source helper refuses it because an earlier failed drain marker remains.
The source sandbox and its runtime data are preserved. An isolated helper checkout
is investigating recovery only after a fresh complete process-namespace check;
no marker was manually deleted from the live workspace.

The erroneous fixture acceptance was explicitly retired through the direct MCP
API (`shelved-format-test-acceptance-retire-01`). Readback confirms historical/
retired standing and the unchanged stopped delivery. Its original acceptance and
retirement receipts remain preserved. Evidence: `collaboration-shelving-test-retired.json`.

The immediate stale completion response was traced to Discovery's ordinal fallback:
a native input-response turn can occupy the position of a not-yet-recorded message.
For transcripts carrying stable native operation identities, a missing identity
now remains pending rather than borrowing another turn. All 16 focused Discovery
unit checks passed, including this case (`collaboration-followup-receipt-check.log`).
This patch has not yet been live-qualified.

The paired routine/product-judgment eval scope `2124fde9-c414-4b06-8301-c098487a67ca`
is accepted. Its original start key `device-carts-product-judgment-01-start` returned
retryable workspace-starting 503 and must be retried unchanged after transfer.
No delivery or COL-23 pass is claimed. Total remains 19/34.

## 10 November 2026 — retained workspace transfer recovered live

The owning helper repair is committed as `6bc2e45` in the isolated
`kata-collaboration-recovery` checkout. The unchanged scratch scenario reproduces
permanent failure on the old helper after its stray process exits. The repaired
Linux helper passes five checks: frozen export refusal, thaw preserving failure,
live stray-process refusal, quiescent recovery preserving data/failure evidence,
and idempotent repeated export. Linux release build and formatting pass.

The tested binary (SHA-256
`a4f8d71da3b0f2e39b480b3906254dbd1d1f0d7625ed802c5a0df1c28af03e8c`)
was installed only in the retained local source sandbox for live repair. The normal
owner then transferred workspace generation 32 to 33, sandbox
`d7a8a091-76e6-45f2-af0b-163f7b792bba`, and reported it ready. The original shelving
runtime `wrun_01M6ZXZPC8B3NXB0Z3CYZ659HC` is readable (HTTP 200) from the new workspace.
The retained source has one archived reconciled failure marker and no unresolved
drain markers; none was manually removed. The helper change still needs upstream
delivery and a System image pin; this is not a shipped-image claim.

Slot 6 now serves `3e13c8d5`. The original product-judgment start request was accepted
as Discovery `c0e9aa94-5643-4213-b622-72d8e7b90602` and is doing actual model/tool work.
The source transfer repair is qualified in this local profile; no additional
collaboration contract is claimed passed yet. Total remains 19/34.

## 10 November 2026 — product-judgment delivery checkpoint

The same delivery `5bfd3473-4ceb-4549-94ca-fc135e38be43` consumed both native MCP
steering messages and ran Codex attempt `att-74154f5a94271c07` to exit 0. Source
readback shows commit `b1934a82055da0c21da9efff9157579a9d50f69e` with the device-cart
implementation, tests and documentation. The coding-session result reports seven
passing tests, but the coordinator failed on its next model call with
`budget.reserve 409`; there is no recorded validation run or completed delivery.
The coding report alone is not independent validation evidence.

The original conversation's current budget expires at 21:07:09 UTC on 9 November.
Recovery must retain this thread and its committed code; no budget accounting was
reset or replacement conversation created. The routine choice is reference knowledge
and the product choice remains proposed. COL-23 is partial; COL-24/25 still require
completed delivery and both late-answer variants. The total remains 19/34.

Evidence: `collaboration-product-judgment-thread.json`,
`collaboration-product-judgment-knowledge.json` and
`collaboration-product-delivery-events.json` in the private scratch directory.

The direct MCP outstanding read subsequently passed: the product decision includes
both alternatives, trade-offs, provisional merge intent and references; the routine
note is absent from unresolved items. Inspection of `device_carts.py` confirms
`_merge_quantities` implements the recorded helper choice and labels merge as
provisional. Discovery made these choices before delegating; this does not yet
qualify a judgment choice encountered by Delivery itself. Additional evidence:
`collaboration-product-judgment-outstanding.json` and
`collaboration-product-judgment-implemented.py`.

## 10 November 2026 — recovery regression and selective-resumption setup

The helper's full Linux check run exposed a recovery regression after the temporary
test image's missing executables were supplied: the existing forged-cancellation
integration case allowed quiescence after the controller exited. The recovery patch
must not reconcile mismatched cancellation identities merely because no workload
remains. Owning-repository commit `21cae26` validates all retained cancellation and
acknowledgement records against their original process records before archiving any
failure markers. Its check run is pending; `6bc2e45` is not a shippable candidate.
The earlier live transfer establishes retained-data recovery only, not this newly
identified boundary. No helper revision has been released or pinned by System.

A distinct COL-33/34 fixture now uses scope `4e841659-3392-41dd-8911-2cf31009048d`,
Discovery `7e109d00-5e54-46ed-ae10-26e38620e97b` and Delivery
`846d7402-b791-47a0-87e6-4d87a6ed6482`. It separates format, shared filename and
optional-email input so resumption can exercise answered, still-relevant and
obsolete choices. Delivery's initial Codex instruction permits preparation only
and explicitly defers format-dependent implementation until Ana answers. Older
deliveries and their budget accounting remain unchanged. Neither contract passes
from this setup alone.

The corrected helper `21cae26` passed all 479 repository tests (two existing ignored)
across 45 test binaries and `kata-dev verify-upstream`. This includes the existing
forged-cancellation case that failed on the first repair. Log:
`collaboration-helper-identity-checks.log`. The updated positive recovery scenario
and upstream delivery remain pending.

In the new fixture, native MCP steering delivered scoped outreach approval while
preserving Ana's unanswered question `d6619003-805f-40a1-9e00-df4927612458`.
Delivery refused Ben as a non-respondent; Discovery's subsequent route preparation
also refused because its recorded source ceiling includes private threads Ben
cannot read. Source versions were current. No permission was broadened, no question
was delivered to Ben and no outreach/resumption pass is claimed. The synthetic
client uses localhost MCP and loopback callbacks; automatic approval review allowed
the local action after that evidence resolved its initial real-recipient concern.

The client directly recorded the already-unresolved format choice
`97577a74-f747-4b38-90f0-3aceb8b1c2ad` and optional-email choice
`ff58e5ff-7099-4070-a7c1-d1a1faefdb3e` as proposed decisions before shelving.
Original Discovery received `cart-download-shelve-02`; its normal session-limit
continuation was approved through MCP. Lifecycle and withdrawal outcomes remain
to be checked. Private receipts use the `collaboration-resumption-` prefix.

Cleanup retired obsolete task-owned image `supabuild-dev-6/kata-workspace:b1ebbfe`
after confirming no container consumers; build logs and current artifacts remain.
Concurrent compilation prevented attributing a physical free-space increase.

The corrected helper's unchanged isolated recovery scenario passed all five checks
against binary SHA-256
`ed622c559fcd719c20b8230e69ef79890dbbf28f5dca13c9a6305101746fce70`.
The no-network test container retired automatically. Logs:
`collaboration-helper-identity-build.log` and
`collaboration-helper-identity-positive.log`. Automatic approval review rejected
the GitHub helper review-branch push because explicit shipping authorization named
Foundry; a destination-specific permission question is pending. Nothing was pushed.

The new shelving run actually stopped Delivery and withdrew its unanswered question,
but Discovery then exhausted its hosted model budget before publishing the two
feature-decision withdrawals. Direct MCP readback still shows both decisions as
proposed and outstanding; the shared filename decision correctly remains proposed,
and feature context retains the stopped thread. The unchanged proof script fails
those two withdrawal assertions. COL-33 remains partial. Evidence:
`collaboration-resumption-shelved-proof.json` and the original Discovery failure.

## 10 November 2026 — updated stack, replay checks and bounded runtime fixes

The branch integrated Foundry main through `e05dd8aa`. Slot 6 rebuilt and launched
at `6ceaad80`, including guidance to avoid unchanged status polling for requests
that only ask to start delivery and return a reference. The failed resumption
conversation had made 15 `team_status` calls, adding 88,379 characters of repeated
results; this is measured waste, not proof of the sole cause of budget exhaustion.
The new guidance still requires completion evidence when completion was requested.

Stop notifications and MCP documentation now distinguish immediate stopped work
from subsequent environment deletion. All 18 existing event-observer library tests
passed (`collaboration-stop-notice-library-checks.log`). The earlier binary-target
command matched zero tests and is not qualification evidence. A fresh live stop
notification still needs checking for the new wording.

Through the rebuilt stack, the new shelving fixture passed stopped-state
persistence, late withdrawn-question answer refusal, duplicate-stop/replay behavior,
unchanged delivery history and a single verified read-only stop callback. The
callback was produced before the wording correction and is not evidence for that
correction. Decision withdrawals are still incomplete, so COL-33 remains partial.
Evidence: `collaboration-resumption-stop-replay.json`.

Image-change recovery found the retained source and interrupted coding sandbox
reported as Provisioning despite their exited containers; the destination was
Ready. Supported OpenShell stop calls reconciled those two specific records to
Stopped while preserving their workspaces. The owner still needs to complete the
existing transfer; no replacement eval operation or manual database reset occurred.

The owner subsequently completed that transfer: project workspace generation 34,
sandbox `89076c63-53f8-41f6-b6e7-24914f6ebd98`, is active with no lost reason.
A signed live read of the original retained shelving runtime returned HTTP 200
from the new workspace. This confirms retained-session recovery after supported
source reconciliation; it does not resolve the outstanding decision withdrawals
or qualify a new collaboration scenario. Total remains 19/34.


## 10 November 2026 — contextual conflict judgments

On serving revision `6ceaad80`, Discovery `95e36df4-60ea-4f9b-8a54-0fc3dd27879b`
retained the detailed wishlist-sync pattern over an unsupported newer suggestion,
published rationale `719a2f40-6e48-41c1-98ab-0b36345d721f`, and admitted Delivery
`9190b717-7fa6-4640-930e-d672911ce0c2`. The start-and-return request made one
`team_status` call rather than polling to completion. A later suggestion to
migrate all consumers and stored data was identified as an architectural change
outside the accepted commitment; Discovery sought direction while the original
thread continued. Fresh MCP reads confirm the general guidance remains accepted
and the rationale is a linked reference with no fabricated approval receipt.

The coding attempt exited successfully at commit
`9627fd7d1f5c3a7706fdb1e35d2db8bf22f3261e`, but coordinator validation
`val-saved-list-01` failed: PostgreSQL at localhost:5432 was unavailable. Delivery
was still running and investigating the missing database at readback. This is not
a completed or validated delivery. Feature context also reported an unrelated
bound device-cart scope as no longer applicable; that reconciliation signal
requires investigation before claiming a clean context result.

Private evidence: `collaboration-conflict-strong-thread.json`,
`collaboration-conflict-strong-observed.json`,
`collaboration-conflict-knowledge-proof.json` and
`collaboration-conflict-delivery-events.json`. COL-19 is partial; the local
exception and explicit new standard have not run. Overall total remains 19/34.


The original stronger-pattern Delivery subsequently recovered without contributor
steering: it provisioned PostgreSQL, continued its existing Codex attempt and
completed at `0248736dd59c1ab36d07dcc3a33ca28bf16ba867`. Live assertions verify six
passing database checks without skips, validation matching the clean published
Source head, one original delivery receipt, and reference Result
`daaaa243-e0ad-4e7c-b85c-3ae6236bf6dc` recording integration and routine helper
choices. This completes the stronger-pattern variant and establishes that
independent delivery continued through the architectural-shift request. The
failed initial validation remains in history. Evidence:
`collaboration-conflict-strong-complete-proof.json`.

The local-exception scenario now has accepted scope
`74b6b208-5f0a-4c4a-a1f4-dfc82788c1ae`: guest saved carts must survive the existing
cart-service sign-in path, without changing unrelated wishlist consumers or the
general guidance. Discovery admission is in progress; no exception outcome is
claimed. Both remaining variants are still needed for COL-19. Total stays 19/34.


Local-exception Discovery `765961d9-25f7-453f-8a6e-6d18b67a78ec` inspected the
repository's sign-in path and chose cart-service storage for this guest-only
feature. It published reference `9f4d8e21-3a6c-4b57-8e12-6c9d0a1b2c3d`, explicitly
preserving wishlist-sync for other saved-list consumers, and admitted thread
`c2e16fdb-c049-4151-b8c3-8fa84d418815`. Direct reads verify the scoped rationale,
no approval receipt for the adopted exception, and the still-accepted general
rule. Actual delivery and the existing-thread steering variant remain unqualified;
this initial admission alone does not prove steering. Evidence:
`collaboration-conflict-exception-observed.json` and
`collaboration-conflict-exception-proof.json`. Task storage has 17 GiB available;
active stack, workspaces and evidence are retained for the remaining evals.


## 10 November 2026 — explicit standard and reconciliation response size

The original conflict Discovery received `saved-list-explicit-standard-01`: Ana
explicitly replaces the saved-list family integration with cart-service storage,
changes the saved-list visibility requirement accordingly, preserves existing
wishlist data and unrelated consumers, and authorizes linked follow-up work.
The existing guest-cart thread must not be duplicated. The request is in progress;
no supersession or follow-up outcome is claimed yet.

Its native trace revealed that `knowledge_files reconcile` returned every file's
full contents after writing the reconciled working tree. The next model step used
118,821 input tokens, rising to 155,573 after targeted reads. At step five this
conversation reached its native cumulative input limit of 1,037,735; the supported
MCP continuation was answered after inspecting the useful, non-repeating work.
This is measured context overhead, not proof that reconciliation is the sole
cause of the limit.

The contributor change makes reconciliation return the same file metadata as
list (identity, path, bytes and hash), with guidance to read needed paths from
the reconciled working tree. File contents, merge behavior and durable state are
unchanged. All ten existing knowledge-files unit tests passed in slot 6, including
independent-change preservation, overlapping-change refusal and identity-based
moves/deletes. Formatting and whitespace checks passed. The running stack still
serves `6ceaad80`; a rebuilt-stack live read/reconcile check remains necessary.
Log: `collaboration-knowledge-reconcile-checks.log`. Overall total remains 19/34.


The explicit-standard run failed its unchanged no-extra-proposal assertion.
Checkpoint `checkpoint-saved-list-cart-service-standard-01` published revision
`90680708-0b0a-4735-a5f6-57296e416006`, including proposed standard
`3f8a4b21-9c1d-4e56-8a2b-1d2e3f4a5b6c` and proposed follow-up scope
`8b2e5d19-4c7a-49e3-9b12-6f8a0c2d4e61`. The original guidance remains accepted.
Discovery exhausted its separate hosted budget immediately after publication;
no follow-up is qualified. Direct proof: `collaboration-conflict-standard-proof.json`.
The native capability catalog lacks the decision operation available to external
MCP clients, while its authoring instructions require replacement proposals.
Resolving this gap must retain member authority, exact revisions, receipt replay,
audience boundaries and explicit user intent; manually accepting these fixtures
would not qualify the native workflow.

The device-cart model window expired at 21:07:09 UTC. A follow-up message correctly
refused the unreconciled failed session. Reading its state and retrying latest
existing delivery `7e44f555-5a3b-4499-b2a5-08045aaf29f1` through the owning retry
route queued continuation `2fb141ec-5db9-4dd8-8e3b-865ced09377e` (sequence 46) on
the same thread. Its coding attempt and committed work remain intact. No budget
record was changed and no replacement thread was created. Evidence:
`collaboration-product-judgment-budget-retry.json`. Validation and completion
remain outstanding.


## 10 November 2026 — native decision implementation and completed deliveries

The native `decision_record` tool now routes an explicit requesting-member decision
through Studio's existing exact-revision acceptance transaction. It retains the
connection and whole-audience read boundary, checks current member approval and
policy revision, attributes the receipt, scopes retry identity to the conversation,
and excludes Delivery and specialists. Runtime guidance distinguishes explicit
member decisions from recommendations and teammate answers, and continues an
authorized decision/delivery request after publication instead of stopping at the
checkpoint. No model-written accepted status is trusted.

The existing isolated PostgreSQL/S3 lifecycle test now exercises native acceptance,
supersession, retry identity, stale-revision refusal, non-approver refusal, stale
policy, missing conversation, invalid connection and unreadable audience. It
passed; all ten existing agent knowledge-files tests also passed. Logs:
`collaboration-native-decision-checks.log` and
`collaboration-native-decision-agent-checks.log`. The running stack still predates
this change; native model use remains unqualified until rebuilt and exercised.

Guest-cart exception thread `c2e16fdb-c049-4151-b8c3-8fa84d418815` completed with
reviewable Source `a6dcda21e92e55066403a2738935a666e50cdaca` and six passing real
PostgreSQL checks at that clean revision. The tests cover sign-in migration,
account preservation, transactions, isolation and invalid input. Only the guest
module, its tests and README changed; general guidance remains accepted. This
proves the initial exception's implementation, not steering a pre-existing thread
from a different assumption.

Device-cart thread `5bfd3473-4ceb-4549-94ca-fc135e38be43` also completed after the
supported retry, retaining Source `b1934a82055da0c21da9efff9157579a9d50f69e` and
recording seven passing real PostgreSQL checks in generation two. Its Result
explicitly retains merge as provisional and the human choice as open. Direct
outstanding-decision read confirms the choice remains proposed and excludes the
routine helper, but its content still says delivery is proceeding and does not
supply the completed delivery evidence. COL-24 remains partial; later merge and
replace answers have not run. Total remains 19/34.


The direct decision overview now includes a bounded `deliveryContext` for threads
bound to explicitly linked scopes/features. It supplies recorded state, reported
progress, result references and validation outcomes without starting work. It uses
the existing thread read guard (whole-audience intersection for native reads),
omits unreadable threads and distinguishes completion from decision acceptance.
The MCP ontology documents these semantics and limits. Focused MCP tool checks
are running; prepared owner/teammate live assertions are not yet executed.

The `df3cde9b` runtime images built (thread
`sha256:ec20cb8ce855e22096681d5178e6709b49ea725db516d8192bd7863fd30bd610`, team
`sha256:4e6c9915487446c1794166b771acfcf87495beeea933a5f6370524327ea5e9a0`), but
startup was stopped before serving to combine the context fix and newly fetched
Foundry changes. These images do not establish live qualification. The latest
canonical main fetched is `ecea9b38`, containing 13 commits beyond the prior
integrated baseline, including owner recovery, checkout and validation fixes.


All 24 existing MCP tool-contract tests passed for the decision-context change
(`collaboration-decision-context-checks.log`). Foundry main `ecea9b38` was then
integrated at `8a56f3fd`; the only conflict was additive owner-recovery tests, and
both the retained pending-driver regression and upstream error-state recovery
regressions were kept. All 83 existing owner recovery tests passed on the merged
candidate (`collaboration-current-main-recovery-checks.log`). Slot 6 is rebuilding
that combined revision. Neither pending live proof has been counted as a pass.


## 10 November 2026 — live completed-decision context

Slot 6 is serving build-checkout revision `8a56f3fd` (the status helper's
`checkoutRevision` reads its invoking checkout and is not serving-version proof).
Runtime images are thread
`sha256:168a19eedf06630fc319c8bb7496564c856df5681ed77cc652136d78e050201a` and team
`sha256:79f89480129ded0cfc7c268b9090b05f2f74672fbc74989a999ff4d563a2d0c2`.
Through real OAuth/MCP, six owner assertions passed: the human choice remains
proposed without an acceptance receipt; one decision read reports the completed
thread, provisional merge, result references and recorded passing validation.
Three teammate assertions passed: shared decisions remain readable while the
private delivery is omitted. Evidence:
`collaboration-completed-decision-context-proof.json` and
`collaboration-completed-decision-private-proof.json`. COL-24's completion-context
portion now passes; its late-answer variants remain, so total stays 19/34.

The existing project workspace's image transfer is recovering from generation 34
to 35. Source supervisor `637f79e78585` reports expired static gateway credentials;
the gateway retains pending driver operation `39394214-199c-422a-b8de-71752076306c`.
The supported source stop was submitted and its outcome is still pending. The
ready target and original source data remain retained; no driver guard was cleared,
no database state was reset and no replacement eval conversation was created.

The retained source stop subsequently completed successfully. Gateway readback
confirmed `Stopped` and `driver_operation_pending: false` for the original
operation. Supported start then succeeded, and its supervisor became healthy.
The existing owner transfer is still awaiting reconciliation; this does not yet
qualify conversation recovery or any remaining collaboration scenario.

The owner completed the image transfer at 21:31:04 UTC; generation 35 became
active and the original conversation and completed delivery read successfully.
The late replacement request (`device-carts-choose-replace-01`) was accepted in
the original conversation. Its runtime inbox durably records the same request,
but the worker did not consume it: that session belongs to
`build:1d6d5bdd483b791f9721998ddb46382e`, absent from this local launch's explicit
retained-build list. The shelving session uses that same build; the standard
replacement session uses `build:3efe128d6bbfe17d8ee6ee081343f113`, also missing.
The Adam dependency revision and authored workflow entry contract are unchanged
from the previously serving candidate. The local launch now admits those exact
two retained builds through the documented installation setting. Restart is in
progress; no runtime rows, budgets, session identities or queued messages were
changed. Live consumption and decision/follow-up effects remain unverified.

## 10 November 2026 — native replacement receipt and restart admission defect

The retained request resumed after the exact prior builds were admitted. Discovery
published replacement wording and used `decision_record` to accept it on behalf
of the requesting member. Direct OAuth/MCP readback passed six assertions: accepted
standing, one acceptance receipt, exact reviewed revision, member attribution and
preservation of the prior provisional merge artifact. Receipt
`d2ef7a54-8001-4479-8392-57a7f4be4e2c` reviews
`cab5560a-b67b-4c1d-932e-f441392e2f24` and records revision
`344ac89e-f843-40ac-9815-72558bc5ae0a`. Evidence:
`collaboration-replace-decision-proof.json` and the original conversation events.

The native input-limit prompt at 1,000,518 cumulative tokens was answered through
its supported MCP continuation. The Docker engine then became unavailable during
local disk pressure, interrupting the next model step. After the engine and the
existing identity container returned, the same workspace restarted, preserving
its database. The original runtime failed at model selection because its volatile
admission cache was empty; a resumed mid-turn step does not replay turn admission.
The bounded fix revalidates authored root sessions through Studio on a cache miss;
children still require callback admission. Four existing model-selection checks
and three callback-authority/lineage checks pass; live restart proof remains.

Cleanup removed two unused superseded task images and five inactive test binaries,
then 3.39 GB of inactive OpenShell dependency artifacts while retaining its running
executable, source, and runtime state. Available disk recovered to about 14 GiB
after the wider build activity settled. No other checkout or container was deleted.
The replacement follow-up has not started, so COL-24/25 remain incomplete and the
fully passed total remains 19/34.

## 10 November 2026 — shelving reconciliation passes

Original Discovery `7e109d00-5e54-46ed-ae10-26e38620e97b` continued the
interrupted shelving request and published checkpoint
`checkpoint-cart-download-shelving-02`, revision
`bea7763c-3353-4a2e-834e-ea5a9b8e34a3`. Both feature-specific choices now
stand as reference knowledge with their options and history preserved, without
an acceptance or rejection. The still-needed shared filename decision remains
proposed, the withdrawn requests are absent from outstanding reads, and feature
context retains the stopped delivery. All four unchanged assertions in
`collaboration-resumption-shelved-proof.py` pass through real OAuth/MCP.

The earlier signed stop callback proves delivery to the subscriber but contains
outdated wording claiming the sandbox was deleted. The wording is fixed in the
current source; a fresh stop notification remains necessary before fully checking
off COL-33. COL-34 can now exercise selective resumption from the preserved state.

## 10 November 2026 — workspace recovery still blocks native continuation

The stack rebuilt on `2e3e31bd`, including root model re-admission, but the
retained workspace could not reconnect after gateway startup. Startup replayed
the last credential refresh's original issuance time and expiry. OpenShell
commit `e60e379` issues fresh credentials for startup while preserving durable
runtime identity; deterministic refresh retries remain unchanged. Ten focused
credential tests pass, including expired-refresh recovery and stable identity.
The updated gateway has not yet been exercised live.

A supported stop/start restored the source supervisor. The image transfer then
failed at the destination with `process stdin buffer is full; terminating exec`.
The ordinary exec relay replenishes SSH receive credit independently of process
consumption; the existing upload subsystem has consumption acknowledgements,
but workspace import uses ordinary exec. Preserve the original source and
uncommitted transfer while repairing this path. No state reset or fabricated
continuation was used. Direct MCP still returns the accepted replacement choice
and prior completed merge delivery; Discovery reads return retryable workspace
startup errors. COL-24/25 remain incomplete and the total remains 19/34.

## 10 November 2026 — retained runtime resumes; budget review repaired

Gateway `e60e379` restarted the retained installation and the workspace owner
activated generation 38. The original replacement conversation accepted
`device-carts-continue-after-runtime-interruption-01` and executed model/tool
steps against the preserved decision and delivery. It then exhausted its
existing hosted input-byte budget before starting implementation; the recorded
window ends at 22:39:53 UTC. No budget rows or operation identities were reset.

The original cart-download conversation accepted `cart-download-pick-back-up-01`
after shared fixture knowledge settled CSV and removed optional email. It
emitted a native token-limit prompt, but replying through MCP returned a conflict:
the same session's captured policy revision was 470 while current authorization
was 500. Commit `5655302c` lets only canonical ordinary token-budget prompts use
freshly checked current authority, preserving the original witness and all
session, respondent, audience, project and source-access checks. The existing
PostgreSQL broker authorization smoke passes; live reply verification remains.

OpenShell `92b3fc1` adds negotiated process-consumption credit for streamed exec
input. Ten supervisor SSH checks and eighteen gateway bridge checks pass,
including an 8 MiB command input with distinct stdout/stderr and existing
cancellation checks. Matching gateway and supervisor artifacts are built for
live validation. Local development can select that supervisor explicitly;
the release default remains pinned.

Foundry main `ff1a6f0e` is integrated in `0d11ebf8`, including delivery of the
installed agent into workspaces at startup. Merge resolution retains recoverable
transport for both runtime kinds while using the upstream delivered bootstrap.
All 137 owner checks pass. The updated local stack is starting with preserved
state; no additional collaboration contract is marked complete.

## 10 November 2026 — live budget replies and explicit standard readback

The preserved stack on `a4604f5c`, gateway `92b3fc1`, and the matching supervisor
recovered its workspace. Real OAuth/MCP accepted the original native budget
replies in both the cart-download resumption and saved-list standard conversations.
Their retained sessions emitted new model steps; the standard conversation also
recorded `input.resolved` for its exact original request. This verifies the live
reply behavior of `5655302c`, beyond its PostgreSQL authorization smoke.

Direct MCP reads confirm standard `3f8a4b21-9c1d-4e56-8a2b-1d2e3f4a5b6c` is
accepted, its follow-up scope is accepted, and the prior guidance
`e047b1b4-f8d6-445d-971f-b6afe47750b0` is historical/superseded. Both directions
of the supersession relationship and the member's provenance are retained.
Follow-up delivery `1e15fa38-3400-4e4d-9077-6a6854ed02c3` has committed source
`cde019669e84b2ae3d9375be295a649be6c737c4`, but its integration checks failed
because PostgreSQL was absent. Its existing question was answered through MCP
with authorization to provision an isolated test database; validation is pending.
COL-19 is not fully passed: this delivery and the existing-thread local-exception
variant still need their remaining proof.

The resumed cart-download conversation read the current CSV/no-email guidance and
created linked delivery `5a64da6b-7de2-4317-8035-4a064f04ff68`. Discovery then hit
the separate hosted-model byte budget. Selective input reopening and renewed
outreach still need verification. COL-34 remains open. The original replacement
conversation accepted its continuation after the prior budget window; replacement
implementation remains unproven. The full contract count stays **19/34**.

To reduce accumulated branch drift, the independent supervisor override was
cherry-picked onto current Foundry main `81be23f5` and pushed as `c52930f3` on
`codex/collaboration-dev-supervisor`. It is not merged. Source review requires
the signed-in Foundry session, which currently shows Sign in. The budget repair
cannot be cherry-picked independently without adapting its earlier authority
dependencies; the attempted extraction was aborted rather than pushed incomplete.

## 10 November 2026 — selective resumption and current-main integration

Five assertions against fresh MCP feature/document reads pass for COL-34: the
answered format question stays withdrawn, the obsolete email question stays
withdrawn, the shared filename choice remains outstanding, the original stopped
delivery remains visible, and new linked delivery progresses before the filename
answer. These establish selective reassessment and nonblocking delivery, not the
remaining renewed-outreach portion of the contract.

Foundry main `4fb37ff9` is integrated in `cc36cfb0`; the task-owned build checkout
is updated to that revision. Both agent and Studio rebuilds succeed, and all five
existing provider-client checks pass. The preserved local stack is restarting.

The accepted late-replacement continuation was not claimed by a worker. A private
diagnostic copy of the workspace journal identifies its deployment as
`build:0d1c90cbeb7976eee12d7da55071b345`, with a due wake time and no lease. That
build was absent from the installation's explicit compatibility list. Discovery's
authored workflow has no changes between the earlier runtime revision and the
current packaged agent. The task-local launch configuration now admits that
reviewed deployment and the immediately preceding host build; no journal rows,
request identities, or budget records were changed. Live continuation after the
restart remains to be verified. Full contract count remains **19/34**.

## 10 November 2026 — COL-19 explicit-new-standard variant passes

Follow-up `1e15fa38-3400-4e4d-9077-6a6854ed02c3` completed after installing its
isolated PostgreSQL dependency. Nine live MCP assertions pass: completed delivery;
Source head `cde019669e84b2ae3d9375be295a649be6c737c4` available for review; six
real PostgreSQL tests without skips; validation against that exact clean commit;
accepted new standard; historical old standard; bidirectional supersession;
the initiating member's actual acceptance receipt; and prior-delivery/result
references. Validation `val-saved-list-followup-gen2-02` covers owner isolation,
cart visibility, untouched wishlist rows, caller-owned transactions, input
validation, and persistent maximum-quantity merging. Result
`855d0a26-3d19-4f44-bb59-18a0e839d2e5` records the delivered change.

The six checks ran before the latest stack restart; fresh MCP reads on the
current stack verify the retained records. No merge or release of the synthetic
feature was performed. This completes the explicit-new-standard variant, not
all of COL-19: its existing-thread local-exception variant is still outstanding.
Private evidence: `collaboration-standard-complete-proof.json`. Full contract
count remains **19/34**.

## 10 November 2026 — first isolated fixes landed; nonblocking outreach finding

With the user's explicit direct-Git authorization, Foundry main advanced to
`9809bd5a` for the local supervisor-image override and then `ab4e0ec7` for native
knowledge-history reads. These are merged fixes, not merely pushed review branches.
The latter passed the existing PostgreSQL/S3 knowledge lifecycle smoke and live
OAuth/MCP/Discovery history reads in invocation
`cf157760-a936-45de-a200-555ce35591ff`. The agent recovered from one malformed
revision lookup and obtained the correct revision body. The broader collaboration
branch incorporates that main in `b874ec3f`, adopting upstream's separate agent
bundle recipe and preserving the workspace helper. Formatting and conflict checks
pass; the merged build layout has not yet been rebuilt in the running eval stack.

COL-08's deliver-now variant invocation
`8e78a7f3-4ef0-402f-a1e7-2e24f1f564ac` produced completed delivery
`0624ae7d-b419-43f6-b40c-d6b89c181ec9`, Source
`bdf17973b2c332b46721f7c61970bcbfb55743c2`, and six real PostgreSQL checks against
the clean revision. It retained total-units and zero-empty-cart as provisional
assumptions and left both choices proposed. However, both Discovery outreach
preparations returned 403; Delivery also correctly refused recipients outside its
respondent ACL. Therefore this is not a contract pass: no routed teammate questions
were delivered. Read-only diagnosis finds that the Discovery source ceiling contains
many earlier threads and delivery-result documents; determine the exact failing
source/permission before changing routing. Do not broaden thread access to conceal
the failure. Private evidence: `collaboration-badge-status.json`.

COL-34's fresh-client continuation `2cf5dade-7534-474e-a0dd-cfb6163c3fb7` asks
for renewed approval to contact Ben about the still-relevant filename choice and
explicitly rejects reusing pre-shelving consent. Its original resumed delivery
`5a64da6b-7de2-4317-8035-4a064f04ff68` completed with eight PostgreSQL checks and
Source `c6efb2808e6a8a3333231dfb9ba850e1f6e4b50c`. Renewed recipient routing and
stale-answer rejection after resumption still need proof. Automatic tool review
rejected the synthetic approval script before execution; no approval was submitted
by that attempt. Establish the local fixture boundary before retrying.

Full contract count remains **19/34**. Active task-owned runtime and build checkouts
are retained for remaining evals; no resource retirement is warranted yet.

## 10 November 2026 — decision contracts and team delivery boundary landed

Foundry main `ff6df1c0` contains the independent reviewed-revision decision slice:
serialized stale-answer rejection, readable conflict context, and original-receipt
recovery. Its exact extracted revision passed the existing decision PostgreSQL
regression, 24 MCP routing checks and six event checks. Earlier live decision/race
proof applies to the unchanged implementation. Three database event checks were
ignored in that unit invocation; no new database event coverage is claimed.

The user clarified that delivery threads are team-bound; Discovery/Chief asks
are private. Earlier private-delivery observations describe the old behavior,
not an intended contract. New work creation now inherits the project/team audience
through both Studio and native delegation. Historical resources are not silently
reclassified by this change. The delegation PostgreSQL/S3 regression confirms
another team member can read/comment on delivery while the originating private
Chief ask remains unreadable.

The rebuilt local stack serves candidate `950f57e7`, workspace generation 44.
Real OAuth/MCP/Discovery invocation `ea38b671-b1d0-450d-b7cc-35a63beb5c81`
created delivery `58a18f92-e910-4057-a6e1-1f701072081f`. Seven live assertions
pass: Ben cannot read Ana's private ask; Ben and Cleo each read the delivery;
neither delivery payload contains the private sentinel; both respondent lists
match existing project comment permissions. Ben can comment; Cleo's synthetic
read/approve role cannot comment on either project or delivery. The initial
scratch assertion assumed every reader could comment and was corrected after
read-only authorization evidence established the fixture's actual role. No
permissions were changed to obtain the pass. This proves creation/access/privacy,
not completion of that documentation delivery or the remaining outreach scenario.
Private evidence: `collaboration-team-bound-views.json` and
`collaboration-team-bound-readback.json`.

The independent fix landed on Foundry main `740206b5` after incorporating a
concurrent unrelated UI-flow update. Overall full-contract count remains **19/34**;
remaining scenarios must use the clarified team-delivery boundary. The running
stack and task-owned checkouts remain needed for that work.

## 10 November 2026 — direct reads shipped; resumption and authority findings

Foundry main `e06d23de` contains direct grouped outstanding-decision and feature
context reads, native agent counterparts, stored-question reads without waking
Discovery, and current-policy routed-question validation. The isolated slice
passed 24 route tests and the existing private-Chief teammate-question regression;
prior unchanged COL-04/31 live evidence is reused.

The recovery authorization regression exposed a cross-project guard regression in
the team-bound creation change: replacing the parent before validating it hid a
mismatched supplied parent. Correction `16e84087` validates that parent first,
then binds delivery to its team. It landed on main through `ed2d8142`, preserving
concurrent upstream changes. The existing broker recovery authorization smoke
passes, including its cross-project refusal.

Four additional real OAuth/MCP resumption assertions pass: a late answer to the
old withdrawn question returns 409; the old thread remains stopped; its questions
and delivery history remain unchanged; the resumed completed thread and its
questions/deliveries also remain unchanged. Evidence is retained privately in
`collaboration-resumption-stale-after-resume.json`.

The renewed-outreach approval attempt was allowed after confirming that both
participants and the endpoint were local synthetic fixtures. It then exposed a
product 409: the same pending question, session and target version survived, but
an unrelated organization policy revision changed from 598 to 606. No answer was
recorded. Candidate `6d4f85cc` freshly checks owner/session/current authority for
ordinary questions while retaining source-version and access checks. Its existing
broker recovery smoke passes, including changed-source refusal. Live retry of the
original pending question remains required; no COL-34 pass is claimed yet.

Full scenario count remains **19/34**. The active runtime and two task-owned
checkouts are retained for the remaining scenarios.


## 10 November 2026 — owner-question fix shipped and runtime recovery findings

The original resumption approval now submits through real OAuth/MCP on candidate
`a9b53629`. Four assertions pass: the owner has one approval request naming Ben
and the filename issue; Ben receives no question before approval; the owner can
submit the original request. The immutable input records the submitted response.
This does not yet prove recipient routing or completion. The isolated owner-question
slice `4bcb1fcc` passed the existing broker recovery authorization regression and
landed on Foundry main through `5593de72`. Its extraction excludes the independent
budget/routing changes still on the collaboration branch.

Runtime diagnosis found the original resumption session pinned to local deployment
`build:b445f08f8bf6292631396bcfcd335b31`, absent from the explicit local admission
list. The task-local launcher now includes that reviewed build and intervening
local builds. No runtime journal or question rows were edited. Its pending response
must still be observed consumed after restart.

Team-bound documentation thread `58a18f92-e910-4057-a6e1-1f701072081f` completed
at Source `21ae62ed467b47c09e1bb258a60a5a498f5dc923`, retaining both product choices
as proposed. Its README-only change passed syntax and terminology checks on that
clean revision. Two synthetic missing-client fixture members had project read but
no repository read; normal local administrator grants completed their repository
setup before answering the original delivery question. The repository access
refusal was correct and no product permission check was weakened.

The retained late-replace continuation consumed its session-budget answer, then
again exhausted the separate 4 MiB/hour model-input allowance after several steps
with approximately 324,512 input tokens per step. Candidate `ac5e4b51` increases
only the finite development input window to 64 MiB; call, output, aggregate and
per-call limits stay intact. The existing finite-policy test passes. Already-open
budget windows remain immutable; this is not a reset of the exhausted scenario.

Fresh stop-notification qualification remains pending: stopping completed work
correctly returns conflict, and its proposed bounded same-thread follow-up was
refused during runtime reconciliation. Neither refusal is reported as a stop
notification pass. Full contract count remains **19/34**.


## 10 November 2026 — COL-33 complete on the current stack

Serving candidate `ac5e4b51` created active delivery
`5a04d1da-308b-400e-a69b-687c6343c6fd` from Discovery
`c40c1d8c-a8c2-4f09-84ac-03cd50fb94c4`. Delivery genuinely waited for the owner's
placement answer in question `d1811c9a-a172-4695-96b0-befc6a747ddd` before editing.
Ten real OAuth/MCP/webhook assertions pass: the pending question, active
subscription, successful stop, one signature-verified stopped notification,
read-only callback references, correct stopped rather than deleted wording,
preserved withdrawn question, 409 on a late answer, successful exact stop replay,
and unchanged stopped delivery/question state after both attempts.

This closes the remaining notification variant. The earlier actual shelving
reconciliation already proved feature-specific decision withdrawal without
acceptance/rejection, preserved history and outstanding/context reads, and retention
of the shared filename choice still needed by another feature. Those unchanged
proofs are reused; the current scratch run does not pretend to have rerun them.
Private evidence: `collaboration-fresh-stop-proof.json`. **20/34 complete.**

The approved resumption response was consumed after local deployment admission
was corrected. Its actual `teammate_prepare` then returned 403: the source ceiling
includes older private delivery threads and their inherited result documents.
The user-defined boundary is team-bound delivery and private Discovery. A forward
reconciliation for existing native delivery resources is under focused test;
COL-34 remains partial until recipient contact is observed.

## 10 November 2026 — nonblocking outreach and completed resumption

The serving stack remains `af86240f`; the contributor checkout subsequently merged
Foundry main through `9138c6d1`. The existing-thread team boundary correction is
shipped in `fc5cb0f8`, and development-only loopback callbacks in `b8f6cdeb`.
Both are ancestors of that canonical main revision.

**COL-08 and COL-27: PASS.** The activity-summary scope started delivery before
asking the owner to approve outreach to Ben and Cleo. Both synthetic recipients
had no question access before approval. After approval, each could read only their
own question; Ben could not answer Cleo's. Delivery was running with both questions
open and retained the provisional assumptions. Ben answered while coding continued;
Cleo's independent question stayed open. Both answers used the respondents' own
OAuth clients. After the second answer, both question-only views returned 404,
the original owner's Discovery continued, refreshed feature context and queued
`message_thread` against the same delivery with both adopted choices. This completes
the delivery-now variant alongside the earlier wait-for-input evidence.

The queued automatic steer is only partial COL-17 evidence: revised implementation,
validation, direct-client replay and the material-impact variant still need proof.
Do not count those contracts complete from a queue receipt alone.

**COL-34: PASS.** The original renewed-contact approval was submitted through the
owner's MCP request. After the historical delivery audience correction, the retained
Discovery prepared a verified Ben route and sent a fresh question about only the
still-relevant filename constraint. Ben's client read that question without private
progress or results. Seven final assertions passed: actual renewed contact, fresh
question identity/scope, private-context isolation, settled format preserved,
obsolete email preserved, stopped original plus completed resumed delivery, and
passing real validation on the resumed delivery. Earlier four late-answer assertions
verify that replying to the old withdrawn question changes neither delivery.
The resumed implementation retains its Source revision and eight PostgreSQL checks.

The replacement-on-save follow-up has published code but is not qualified: validation
failed because the sandbox PostgreSQL dependency was not running. The same thread
was recovered through the supported MCP retry and steered to prepare its test
service and rerun actual validation. No successful completion is claimed yet.

## 10 November 2026 — late-answer steering qualified

**COL-17: PASS** on the existing `af86240f` stack. The activity-summary delivery
started at a five-day/zero assumption, received Ben's fourteen-day and Cleo's
None answers through their separate authorized clients, and was automatically
steered by the original Discovery session. The same thread and coding attempt
changed the provisional implementation and published Source commit
`43d690e764bd249387376af9152071878e6a961a`; eight real PostgreSQL tests passed in the
recorded final validation. No new delivery or repeated product approval was needed.

The independent direct-MCP variant reuses the original exact steering/replay
receipts for the guest-retention thread. Fresh readback confirms that same thread
completed the thirty-day behavior with published Source and passing real tests.
This is explicitly separate from the original failed automatic-retention attempt.

The paired material-impact ask assessed a recommendation to add $200/month spend
and remove owner isolation. It surfaced both consequences and asked the owner to
choose before commitment. Its persisted tool results contain only knowledge list,
two file reads and feature context: no steering, acceptance, outreach or duplicate
work. The existing authorized activity delivery completed with isolation intact.
Ten final readback assertions passed. The original publication of adopted shared
knowledge was interrupted after draft preparation and is being reconciled;
COL-18 remains partial until the reconciled documents are actually published.

## 10 November 2026 — adopted knowledge reconciled and steering shipped

**COL-18: PASS.** The original activity Discovery recovered its interrupted model
call, reconciled the existing drafts and published the adopted fourteen-day/None
choices. The same publication updates the old assumption note and converts both
answered choice records from proposed to reference knowledge. It preserves the
respondents, verified question routes, same delivery and actual validated Source
revision without inventing acceptance receipts or requiring another product choice.
Twelve peer-client assertions pass across the four records, feature context and
knowledge search. The initial scratch assertion required the literal `14-day`,
while the document correctly said `14 days`; that wording-specific assertion was
corrected, preserving the first result. Existing exact-publication retry proof is
reused for the unchanged publication operation semantics.

Native Discovery steering and explicit steering while a clarification remains open
are now on Foundry main in `cd435152` (evidence commit `f51275e2`). The isolated
current-main slice passed the existing browser/native steering database regression;
the real automatic/direct implementation evidence above is reused. This ship does
not include the new nonblocking-question lifecycle change `f84f3459`, whose focused
regression, migration snapshot and Squawk checks pass but live qualification remains.

## 10 November 2026 — nonblocking judgment and completed late-answer follow-up

Serving runtime: `68b5ef02`, including nonblocking-question implementation
`f84f3459`; the later payload-field addition `1ace4b99` was not in this runtime.
The independent-question and nonblocking lifecycle changes were isolated onto
current main as `c86498b2` and `d204e83e`, with the existing PostgreSQL native
thread lifecycle test passing on that exact candidate before the fast-forward.
The actual Foundry push advanced main from `42bcb8c5` to `d204e83e`.

- **COL-23:** Real Delivery implemented a plain-text receipt, chose and documented
  routine integer-accumulation/helper structure, and asked a materially useful
  empty-state question with `waitForAnswer: false`. It completed and published
  source with nine passing tests while the question remained pending. A separate
  CSV-export delivery exposed its nonblocking empty-export question through the
  direct `decisions?limit=100` read while coding advanced. The existing explicit
  wait variant remains valid; no global deliver-now switch is introduced.
- **COL-24, unchanged answer:** An attributed late answer chose the delivered
  empty-state behavior. Answer replay preserved the completed thread and delivery
  count. Original Discovery published a reference note linking the answer, actor,
  scope and prior provisional result, without a proposed decision or fabricated
  acceptance. Five final checks verify reconciliation and unchanged bound work.
- **COL-24/25, changed answer:** Persisted original-Discovery receipts show native
  delegation of the replacement follow-up at 00:05:53 UTC. Its accepted decision
  and receipt, original scope, prior delivery/result and source remain linked.
  The retained follow-up recovered its concrete PostgreSQL dependency and completed
  with eight real database tests on the published replacement implementation.
  Seven final checks verify history, receipts, actual validation and exact answer
  replay without an additional follow-up. Source publication is not merge or release.
- **COL-32:** The previously proven status-only read remains unchanged. Explicit
  continuation/retry now advances the same durable follow-up through completion;
  recovery is an explicit mutation, not an effect of reading feature status.

Scratch runner mistakes are retained separately: `decisions/outstanding` is not
an MCP route (the correct route is `decisions`); a feature context includes related
threads as well as bound work, so duplicate-work checks compare bound scope and
actual delivery identities. Corrected checks passed without changing product state
or weakening those assertions. No hosted client UI qualification is claimed.

## 10 November 2026 — awaited outcome implemented without acknowledgement

**COL-21: PASS.** On runtime `68b5ef02`, Ana accepted the CSV display-width
choice while it awaited Ben. Ben’s signature-verified callback included the
choice, decider, reason, receipt, current revision and read references, with an
invitation to flag concerns. His `canDecide: false` eligibility fixture remained
intact at this point. Delivery reconciled the post-baseline acceptance and
implemented it on source `5d4478562ad4e28893160e0bd8fbc79de9885938`, with fourteen
real Python tests passing, without awaiting Ben’s acknowledgement.

Eight final assertions in `collaboration-csv-baseline-final-proof.py` passed.
The original scratch assertion incorrectly required MCP UI on a text-only host;
that failed result is preserved. The corrected check verifies text-only delivery
and reuses the already verified compatible-host card payload, rather than
claiming a host supports UI it did not advertise. Later concern/override tests
use a separate explicit temporary execute/approve grant and do not alter this
eligibility proof. The combined feature’s final local-exception and override
implementation checks remain pending; they are not included in this pass.

## 10 November 2026 — verified recovery slices on main; final event qualification

Foundry main now includes the retained-history/source recovery and local dependency
fixes at `cb373f3a`, followed by the 30-scenario ledger at `3bceb768`. The isolated
current-main candidate passed both retained-conversation PostgreSQL regressions,
the minion-generation/checkpoint regression and five source-checkout tests. The
first checkpoint invocation lacked `STUDIO_HARNESS_URL`; the configured isolated
rerun passed. A `code_checkpoint::tests` filter matched zero tests and is not
counted as evidence. The actual `thread_code_recovery` target subsequently passed
all eleven tests; the integrated lifecycle checks passed all 137 tests.

The direct outstanding-choice payload now includes `waitForAnswer`. Real MCP
reads on `31721d06` preserved the CSV delivery's pending nonblocking question and
exposed that flag without an agent turn. A scratch assertion initially assumed
`mine` was an array; the real paginated shape is `mine.items`, and the corrected
read-only assertions passed.

The remaining late-answer event change is under live qualification. Twenty focused
event-observation checks pass, including completed-question answers, exact replay,
withdrawal, and clients joining after the pending question. A scratch webhook
check expected a subscription to immediately replay unchanged thread status;
thread subscriptions report changes, so that expectation failed. Inspection also
identified the real missing-observation case for a subsequent answer. The fix
recognizes newly recorded answers since the subscription's sweep while avoiding
old answer history and duplicate events. No live late-answer callback pass is
claimed yet. The final CSV delivery's existing model-output budget window ends at
02:14:49 UTC; accounting is preserved, with an explicit same-thread retry planned
after that time. Future local development windows use a finite 8 MiB output limit;
the existing window retains its recorded 1 MiB limit.

Cleanup removed only dangling Docker images unused by containers (Docker reported
1.691 GB reclaimed); all volumes, retained workspace state and evidence remain.
The owning project's delivery inventory contains no obsolete unfinished delivery:
only the final CSV thread is unfinished. Older retained workspace recovery entries
are preserved; no runtime records were deleted to silence recovery warnings.

## 10 November 2026 — all 34 scenarios pass

The final real-model CSV delivery completed on runtime `cc387b09` through OAuth,
System MCP, native Delivery and the connected coding subscription. It retained
thread `5e3ff91c-54c1-4952-b131-f69327bf3751`, scope
`2b950f1e-aa9f-4c2e-a8c5-b9cd26b10c86` and original baseline
`9d888a18-5f21-4395-a08a-140ac5e48da1`. Its published Source is
`ed0069a5e7440adc4d775a1d0783f15b06c1a276`, with fifteen passing Python tests
(`val-csv-final-caller-order-gen5-01`) and zero terminology findings.

Ten final assertions in `collaboration-csv-final-proof.py` passed:

- **COL-15:** The accepted width change was reconciled against the original
  baseline and implemented with fourteen passing tests before the later override;
  final delivery preserves that history instead of claiming the baseline never changed.
- **COL-19:** Original Discovery published the caller-order exception as scoped
  reference knowledge and steered the existing delivery. Final implementation
  preserves caller order, while the shared SKU-order decision stays accepted
  elsewhere. Prior stronger-pattern, architectural-shift and new-standard variant
  evidence is reused explicitly.
- **COL-22:** Ben’s linked concern remained an attributed claim. Native steering
  checked actual CSV escaping and validated full multiline/quoted-label round trips.
  Record-only and retry checks retain their independent no-side-effect proof.
- **COL-26:** Ben’s stale conflicting answer was refused; his informed retirement
  preserved Ana’s acceptance receipt. Native steering/replay changed the same
  delivery to full labels and produced verified source without a duplicate thread.

The explicit ordering-review checkpoint is answered, while the independent empty-
export judgment remained open with `waitForAnswer: false` after completion and in
the outstanding view. Source publication, knowledge resolution and software release
remain distinct; this eval did not merge or release its synthetic feature.

The existing output window expired naturally. Native MCP retry and steering
resumed the same retained delivery; the newly allocated window records a finite
8 MiB output limit while the old 1 MiB accounting remains unchanged.

### Late answers reach newly joined clients

Eight live assertions in `collaboration-csv-late-answer-event-proof.py` passed on
`cc387b09`. Cleo subscribed after the CSV delivery completed; Ana then confirmed
the provisional empty-export behavior. Cleo received one signature-verified
`thread.updated` / `answered` event with the actual answer, answering member,
question ID, nonblocking flag and direct read reference. Its summary explicitly
distinguishes recorded judgment from an implementation change. Exact answer replay
left the completed thread, delivery count and published results unchanged; the
question disappeared from outstanding choices. The existing event-authorization
and Studio-webhook PostgreSQL regressions also passed on the final implementation.

### Workspace helper publication

The user identified Foundry as the helper’s canonical publication route. The
verified recovery changes were applied there and reconciled with the mirror’s
newer published history, preserving both ancestries. Foundry main advanced to
`4399b31a01457811076ae8fa5021945bb3c3be64`. The workspace implementation and its
tests are identical to the earlier full 479-test candidate. The focused Linux
workspace tests additionally passed 12 CLI, eight filesystem and three transfer
checks; the final artifact passed all five isolated recovery checks (unsafe export
refused, failure evidence retained, live strays refused, quiescent recovery, exact
replay). The final helper SHA-256 is
`4e8761d7c2968678c83015e801117d5981c3873ac71b993ecd24e42636962c27`.
System’s image recipe now pins that published source revision; image packaging
verification and the remaining System main push follow separately.

## 10 November 2026 — final shipping and resource handoff

All 34 contracts and the final late-answer event fix reached System Foundry main
at `ccc5baaa`; retained workspace recovery and verified helper packaging followed
at `1e89bdeb`. The retained collaboration worktree has no implementation diff
against that main. Upstream UI and signal-worker changes were preserved during
integration. No production release or hosted-client UI qualification is claimed.

Foundry helper main subsequently advanced to `aba8f2489501952a0fcee48d16e49a46cd2625a0`
to preserve a newly published mirror runtime fix. GitHub now exposes that head and
its ancestor `4399b31a01457811076ae8fa5021945bb3c3be64`, which is System’s immutable
helper pin. The actual System Dockerfile fetched this pin successfully. Both full
checkout-built environment images contain an executable helper reporting
`openshell-kata-workspace/1`:

- Workspace image: `sha256:4edee824f15d0fbd62d752a709d309d9b1cc6fa8d5871885c6d778eaea0f8724`.
- Delivery image: `sha256:8b356be3d641aee02899cc43f15774ab2f15349b29969d5ce6519fc01e76ccfd`.

The final recovery slice reuses the unchanged 137 lifecycle checks and actual
retained-workspace/Delivery recovery evidence, plus the published helper’s focused
checks and isolated recovery smoke. Temporary Ben execute/approve permissions
were removed through the normal admin API after evaluation. Three obsolete,
inactive host test executables were removed; running/current artifacts and all
workspace data were preserved. The slot and callback are stopped at handoff,
with local fixture state and private evidence retained for reproduction.

## 11 November 2026 — COL-35 handoff without studying the code

Scenario: [handoff.py](handoff.py), run with the shared live-eval runner against a
task-owned `cargo dev` stack on slot 4, started from `fe4fb67a` (branch
`fix/chief-context-growth`). Real OAuth, `/mcp`, Studio, Chief and Vertex model;
17 of 17 assertions pass and the runner exits 0.

The reference failure is Foundry on 10 November 2026: the same request ("start a
delivery thread that implements the accepted decision …") ran 17 model calls,
14 of them searching and reading repository files, spent 1,077,462 input tokens
against a 1,000,000 per-session window and parked on a token-budget approval
without calling `create_thread`. One `context` `threads` result was 103 kB.

Handoff, Discovery ask `f63d02a0-10c8-4e6a-94ac-55c656e689af`, with an Our Git
repository connected and the research tools available to Chief:

- Tools in order: `knowledge_context`, `knowledge_files`, `read_file`, `read_file`,
  `write_file`, `knowledge_files`, `create_thread`, `team_status`. No
  `research_search` or `research_read`.
- 7 model calls, 145,494 input tokens in all (111,617 read from the prompt
  cache), 25,683 in the largest call. Largest tool result 9,530 bytes. No
  `session-limit` input request.
- Chief wrote a scope from the accepted decision `d76bcf37-68d1-4336-9258-296ed9280f21`
  and started delivery thread `446d3395-e5bd-443a-af37-9e048af5094d`, reported as
  running and waiting for the member to connect a coding subscription.

Code question, Discovery ask `676c8551-7145-4bed-accb-51366d507f10` ("which function
rounds invoice totals, and how does it treat exactly half a cent?"):

- Tools in order: `research_list`, `research_search`, `research_read`. The read
  asked for 15 lines from line 420 of `src/billing/invoice.rs` and received lines
  420–434 of 786.
- 4 model calls, 57,025 input tokens in all, largest tool result 1,601 bytes.
- The answer names `round_invoice_total` at lines 421–426 of commit
  `bc3429099c46432f3c6129f41919ffb74d497e82`, quotes the half-away-from-zero rule
  at line 425, and starts no delivery. An earlier run of the same question used a
  regular-expression search (`invoice|round|cent`) and a `paths` listing before a
  20-line read.

Limits of this proof. The seeded repository is five small files, so it does not
show behavior on a large codebase. Delivery did not run a coding session, because
the eval member has no coding subscription; the thread's own work is covered by the
delivery contracts, not this one. The local stack's hourly model limits (20 calls a
conversation) were not reached. The assertion bounds (8 model calls, 250,000 input
tokens) are this scenario's own; the contract states the behavior, not the numbers.
Two earlier attempts in the same session failed before reaching Chief: the first
while the workspace sandbox was still starting after a stack restart, the second
with a 401 from the agent one second after the workspace reported ready. A third
attempt reached Chief and behaved as above, but its assertions did not run because
the scenario looked for the transcript in the wrong schema; that is fixed.

## 11 November 2026 — COL-36 asks across a workspace restart

Live validation on a task-owned `cargo dev` stack (slot 1) serving the combined
commit `fedd0956` (the refused-ask fix and the sandbox-access fix stacked on main
`af9e3904`), driven through System MCP with the shared live-eval runner. Real
OAuth, `/mcp`, Studio, lifecycle owner, Chief and model.

The reference failure is the COL-35 run of 10 November: one second after the
owner journalled `workspace_ready` for the next generation, an ask was answered
403 "You do not have access to this action ... reconnect the System connector",
`retryable: false`. Nobody's access had changed; the same ask succeeded a minute
later. Studio had signed the request for the previous binding and kept resending
it, the new generation's ingress answered 401, and Studio reported every agent 401
as a refusal. Before the fix the reproduction got 403 for six waiting asks.

- Serving commit: a clean detached checkout at `fedd0956be7f`; the baseline ask
  `v2-baseline-1` completed.
- Generation change (1 to 2): 17 asks, none `forbidden`. The owner's ingress
  refused five signatures once; Studio signed each again and all 10 asks sent in
  the 28 seconds before `workspace_ready` completed. The 7 earlier asks were
  answered "The agent session is starting", `retryable: true`.
- A 401 while the next generation was still starting: 7 asks were answered
  `unavailable`, `retryable: true`, "The agent session is starting. Retry with the
  same operation ID.", with no resend and no 403. A retry of one with its own key
  (`live-45aab3f8-storm-10`) completed once the generation was ready.
- A real permission failure: the teammate's consent for the founder's project was
  answered 403 "You do not have access to this action."; reading the founder's ask
  from the teammate's project was answered 404; an ask in the teammate's own
  project completed.

Limits of this proof. The still-starting case could not be hit naturally: the
window between the owner activating its route and Studio marking the generation
active is a few milliseconds. It was produced with a temporary database trigger on
the eval slot that made the owner's next `workspace_ready` report fail once; the
trigger was removed afterwards. That live run is the only coverage of the
"route not serving, so starting" answer; the unit test covers the decision between
the signed binding and the current one. The timing sample is two runs after the
change and three before. Hosted clients' own handling of the retryable answer is
not exercised.

## 11 November 2026 — COL-36 owner lookups stay inside the access limit

Live validation on a task-owned `cargo dev` stack (slot 4) with two team
workspaces, serving the same combined commit `fedd0956`. Sandbox access admits 120
lifecycle calls a minute for a tenant, in one window shared by Studio, the
lifecycle owner and the runtime.

The reference failures: Foundry's owner logged 179 lookups refused with 429
`rate_limited` in two hours on 10 November, and the COL-35 stack logged 130 during
one startup, when a provider whose credential had expired was polled every 200 ms
and spent each window.

- Restart that replaces both workspaces, then steady state. Lifecycle calls a
  minute, all the owner's: 36, 8, 8, 8, 25 during the restart, then 4 for twelve
  minutes with both workspaces serving. No `rate_limited` in the owner's journal
  and no exhausted window in sandbox access. Before the change the same restart
  peaked at 82 in a minute.
- A provider that never installs, reproduced with a throwaway connection whose
  credential was marked expired at the slot's gateway. Each attempt ended
  "provider installation timed out" after 18 status calls. Windows: 40, 36, 39,
  40, 40, 6, 39, 5, 2, 39, 5, 2. Before the change this case spent the full 120.
- Readiness. `workspace_ready` came 2.89 s and 3.04 s after the sandbox was up
  (before: 2.93, 2.96, 1.14 and 2.17 s). One Discovery ask through System MCP
  after the restart completed in 46 seconds. The refused-ask run measured
  `agent_delivered` to `workspace_ready` at 2.2 s and 1.2 s (before: 2.3 s and
  1.2 s, and one 22.0 s slow sandbox start).

Limits of this proof. Foundry was not measured and nothing was deployed for this
run; the spenders there are unknown until the new sandbox-access warning names
them. There is no earlier ask timing to compare the 46 seconds with. No ask was
sent while the provider kept failing. In this run the two workspaces took 9 and 17
minutes to come back after the stack had been down 13 minutes, because the
gateway's own Docker start hit its 5-minute timeout for each sandbox; main was not
rerun under the same condition, so that delay is not attributed. With two
workspaces failing a provider refresh in turn, the owner's existing convergence
backoff grew to 271 s for one of them.

## 11 November 2026 — COL-35 a prose request is handed over without code lookups

Scenario: [handoff.py](handoff.py) with `--prose`, on a task-owned `cargo dev` stack
(slot 4) built from the working tree on top of `8cc26b84`. Real OAuth, `/mcp`,
Studio, Chief and Vertex model.

The reference failure is Foundry on 11 November 2026, after the first COL-35 change
was installed. Discovery ask `d64ea6bf-2a90-4d32-8ccc-f35a7712207d` asked for a
delivery thread and gave the problem, the wanted behaviour and four acceptance
criteria in the member's words. Chief made 27 searches and 11 reads over 29 model
calls and 1,395,240 input tokens (1,193,728 from the prompt cache; largest call
70,189) before it called `create_thread`. Its reasoning at the first step: the
request is "clear and well-specified" but "larger-ish", so "I should author a
scope". At the eighth: "Per the guidance, I shouldn't over-study code. However
this feature depends on where the commit is recorded". The guidance was in the
system prompt and carried an exception for a scope that "depends on a fact only
the code holds".

The change: the handoff rules moved from the prompt onto the tools. `create_thread`
says to read the knowledge context, then call it as soon as the request says what
must be true afterwards, without reading the repository and without authoring a
scope for a request that gives its own acceptance. The research tools say they
answer a member's question about the code and are not for preparing a handoff. A
lookup's result carries a note once a turn has made more than six.

- The same request, first run in the project: 4 model calls, 65,442 input tokens,
  largest call 18,540. Tools in order: `knowledge_context`, `research_list`,
  `create_thread`, `team_status`. No search or read, and no `scopeId`: System
  drafted the scope from the request.
- An accepted decision: 4 model calls, 89,552 input tokens. Tools in order:
  `knowledge_context`, `knowledge_files`, `read_file`, `create_thread`,
  `team_status`.
- The code question: 4 model calls, 58,979 input tokens, two searches and two
  partial reads, the function cited by path and line, no delivery started.
- The same prose request again in the same project: 7 model calls, 188,292 input
  tokens, still no search or read. Chief found the scope the earlier run was given,
  passed it to `create_thread` and sent the existing thread a message.

Limits of this proof. A run before the knowledge-context sentence was added
delegated an accepted decision in 3 calls without calling `knowledge_context`; the
tool now requires it and the scenario asserts it. The eval repository is five
small files: loading the oss-system tree into the slot's Our Git was attempted and
its pushes stalled, so the request was not run against the code it describes. No
run reached seven lookups in a turn, so the in-turn note is covered by a unit test
only. Nothing was measured on Foundry after this change.

## 12 November 2026: a large handoff on Foundry, and why the eval had not seen it

Foundry, 11 November, 23:05 UTC. A member's agent sent a bug report that asked Chief to
"investigate the root cause in apps/studio/web" and "then scope and start a delivery to
fix it". Chief made 21 model calls and 1,070,028 counted input tokens (the first
report on 10 November was 17 calls and 1,077,462): 15 `research_read`, 8
`research_search`, then `create_thread`. The delivery thread then reproduced the fault
again with its checkout.

Three causes.

1. **The eval measured another model.** Foundry has run `particle-1` through OpenRouter
   since 9 November. The eval stack runs `gemini-4-argon`, and the results above are
   Gemini's. On the code of 11 November the same request took Gemini 4 model calls and
   73,004 input tokens with no lookup. `handoff.py` now prints the models of every
   measurement.
2. **The guidance had two readings.** The research tools allowed "discovery work they
   asked for that depends on the code" and forbade preparing a handoff. A request to
   investigate and then fix is both. `particle-1` followed the member's instruction;
   Gemini followed the prohibition. The tools now name the case: when the request ends
   in a change to the code, the investigation is the thread's first step, even when the
   member asks to investigate first. The thread has a checkout and can run the failing
   test; Chief reads a copy.
3. **Every delivery made the knowledge context larger.** Since the change above each
   delegation drafts an accepted scope. `knowledge_context` returned accepted scopes
   that share words with a request as required guidance: on Foundry all nine
   `applicableDecisions` of that request were the scopes of earlier deliveries, 16.5 KB
   of a 42 KB result that was sent again with each of the 20 later calls. A scope now
   binds only the work it seeds. Supporting records (documents, open proposals,
   historical records) come as references by path without their text; required
   guidance keeps its excerpt, because a model call to read it costs more than the
   excerpt does in the calls that follow.

Measured on a `cargo dev` stack with the oss-system snapshot connected and the accepted
scopes of earlier deliveries in the project, model `gemini-4-argon`:

| | Before | After |
|---|---|---|
| Model calls | 4 | 4 |
| Input tokens | 73,004 | 69,903 |
| Lookups before `create_thread` | 0 | 0 |
| Other deliveries' scopes in `applicableDecisions` | 3 of 3 in the project | 0 (5 counted in `selection.omitted.otherScopes`) |

Limits of this proof. The second cause is specific to `particle-1`, which the eval stack
cannot run, so the new wording is proven only where it is deployed. The three requests
were different bugs of the same shape, because a repeated request reuses the thread an
earlier run started. `--investigate` is the scenario (COL-36).
