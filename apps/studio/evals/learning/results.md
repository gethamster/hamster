# Learning eval results

The [contracts](../../docs/learning-eval-contracts.md) describe observable
workflows. Existing source and tests informed their expected outcomes. The first
live run in this family is LEARN-06's, below.

## Scenario checklist

| Scenario | Status | Evidence |
| --- | --- | --- |
| LEARN-01 | NOT RUN | Retain the delegated client attestation, fact ID and version, exact replay and repeated-wording result, fresh client search and actual answer, and a second member and shared Delivery control. |
| LEARN-02 | NOT RUN | Retain the shared correction reference, capture ID, publication and duplicate refusal, Ben’s decision request and proposal read, proposed and accepted revisions, Ben’s receipt, and bindings before and after acceptance for a matching and unrelated scope. |
| LEARN-03 | NOT RUN | Keep the original and corrected versions, stale-version refusal, forget receipt, new-turn recall/search, suppression and reindex result, and explicit remember-again receipt. Keep prior chat history separate from current memory. |
| LEARN-04 | NOT RUN | Retain the human-source capture, verified run identity and outcome, fact origin and citation, and a fresh read and answer after settlement. Include forwarded and shared-message controls and prove no project publication. |
| LEARN-05 | NOT RUN | Retain the isolated snapshot and verifier result for a protected edit and quoted instruction, unchanged memory head on rejection, and the owner-only offer from a separate supported run. Confirm project knowledge is unchanged. Use the owner-authenticated browser API for status evidence because this build has no lesson-offer screen. |
| LEARN-06 | PARTIAL | On 2026-11-27, see [LEARN-06 first live run](#learn-06-first-live-run) and [the shared-record run](#learn-06-shared-record-run). Code and private evidence, applied batches, System receipts, learned term revisions and the private-only hold were retained; shared thread-message evidence and the next Chief context read were not exercised. |
| LEARN-07 | NOT RUN | Keep the prior and corrected or undone feed entries, term revisions and attribution. Run learning again with conflicting evidence and prove it cannot rewrite the human correction or reintroduce the suppressed term. |
| LEARN-08 | NOT RUN | Retain imported and stored bytes, document ID and before/after revisions, the stale-save refusal, historical read, and a search hit beyond the first unfiltered page. Include an unreadable-record control. |
| LEARN-09 | NOT RUN | Keep the old accepted, proposed replacement, accepted replacement and historical revisions, reviewed acceptance or retirement receipts, and matching bindings at each transition. Include a rejected replacement and unrelated scope control. |
| LEARN-10 | PARTIAL | Baseline on Foundry, see [LEARN-10 first day](#learn-10-first-day-on-foundry-lessons-served-never-cited). Keep the guidance and lesson reads that recorded uses, the citing comment, the client measure and the Studio page, and an unused lesson as a control. |

## LEARN-06 first live run

Run on 2026-11-27 on a local `cargo dev` stack (slot 3) at oss-system `bb32c223`
(vocabulary phase 1: Our Git scan, no wait for a quiet project, status over MCP).
The project held a one-commit snapshot of oss-system main (`b97169f0`, 3,183 files)
in the stack's Our Git, two published documents, and one delivery thread left
`waiting` for a coding subscription for the whole run. Calls went through the
live-eval MCP harness as the seeded founder.

- **Capture.** Three Discovery asks sent over MCP were captured as private
  (`personal`) evidence: `eaeaf7b5`, `29059737`, `75471542`.
- **Code.** Studio's five-minute check scanned the Our Git base branch on its own:
  14,883 anchors in 17 bootstrap areas (identifiers capped, `incomplete:
  identifiers`).
- **Runs.** 20 runs: 12 applied, 7 no change, 1 rejected (8
  `unsupported_definition` refusals, which reject the whole batch). The
  vocabulary grew from the 5 starter terms to 21 (18 learned, 3 seed). First
  applied change: run `f2a11c03`, change `b7181474`, term `1cf87ae1` (Agent),
  revision `fe0411aa`, accepted by System vocabulary.
- **While delivery runs.** With the schedule set due by hand and the delivery
  still `waiting`, a `learn` run (`0afe2950`) was claimed 8 seconds later.
- **Private-only hold.** "Sandbox recycle", named only in `75471542`, was held,
  not published: `read vocabulary/status` lists it under `held`, and
  `read vocabulary` does not.
- **Not exercised.** Shared thread-message evidence and the next Chief context
  read and scoped output.

Findings: many bootstrap terms name code folders ("A discovery area in
oss-system covering …") because area evidence is only identifiers and anchors;
one unbacked definition rejects a whole batch, and the next run then often
proposes no change for its area.

## LEARN-06 shared-record run

Run on 2026-11-28 on a local `cargo dev` stack (slot 9) at the branch
`maxtuzz/vocabulary-learning-phase-2` (vocabulary phase 2: the shared-record sweep,
corroboration of agent-written names, per-operation verification, folder-name refusal,
lineage and gauges in `read vocabulary/status`). Calls went through the live-eval MCP
harness as the seeded founder and teammate; Chief ran on Vertex.

- **Record.** The project held a snapshot of oss-system main (3,190 files) in Our Git; the
  repository's 321 Markdown files published as knowledge (four ADRs as proposed decisions:
  three accepted in Studio, one by the founder's agent on request over MCP); two threads
  Chief opened; 220 commit messages as the two members' comments, three delivery sandbox
  comments, and one founder comment over MCP. The 220 comments were written straight to
  the thread record because a thread comment over MCP overflows a debug Studio's stack
  (the lesson on that; Studio was later built at `opt-level = 1` and the MCP comment
  worked).
- **Sweep.** The five-minute sweep recorded the documents, 2 thread titles and 223
  comments, at most 100 a pass and never past 400 waiting (one pass took 21 comments with
  379 waiting). Documents were agent-written until a person accepted them; the agent's
  on-request acceptance matched its `mcp.decide` audit row and did not count.
- **Runs.** 17 code-area runs (3 applied, 13 no change, 1 rejected), then 28 learning runs
  (19 applied, 8 no change, 1 rejected). The vocabulary grew from 5 starter terms to 59 (54 learned),
  17 of them citing people's thread comments. Each term in `read vocabulary/status` lists
  its sources (thread comment, document, code area, private message) and `changedBy` with
  run and agent build.
- **Partial batches.** Nine operations were dropped while their batches applied:
  `unsupported_definition` 3, `uncited_or_foreign_evidence` 3, `name_not_in_evidence` 2,
  `folder_name` 1. Two runs were refused whole because their only operation was refused: a code-area run
  naming the `dependency-preparation` folder, and a learning run with one unbacked
  definition. Dependency preparation was later learned from
  documents' prose as a process.
- **Folder names.** No "X area in oss-system" terms. Federation and Dependency preparation
  were refused as folder names in code-area runs; Foundations was learned from prose as
  the component.
- **Corroboration.** Standby slot and Area digest, written only in delivery sandbox
  comments, were held as `agent_only`; Release lane, also in the founder's comment, was
  learned with two thread-comment sources. Status listed 11 agent-only names by name and
  2 private-only names by count. The private Release lane evidence an earlier run held was
  requeued when the founder's comment was swept.
- **Finding fixed during the run.** A learning run over 20 documents exceeded the 64 KB
  tool result, cutting off its candidate anchors; the snapshot now shares a 24,000
  character budget across its evidence and shows 200 characters of each term's definition.

## LEARN-06 and LEARN-07 term shape run

Run on 2026-11-28 on a local `cargo dev` stack (slot 3, the phase 1 state: oss-system in
Our Git, 21 learned and starter terms) at the branch `maxtuzz/vocabulary-learning-phase-3`
(vocabulary phase 3: relations between terms, a person's instruction on a term, and
retirements with a fixed reason in `read vocabulary/changes`). Calls went through the
live-eval MCP harness as the seeded founder; Chief and the runs used Vertex. Studio ran
with `RUST_MIN_STACK=16777216`, since an MCP comment overflows a debug Studio's stack.

- **Record.** Chief opened two threads on request; 40 commit messages and six sentences in
  the founder's own words went on them as comments ("Sandbox Policy is part of Sandboxes",
  "a Native-agent AX sandbox is one of our Sandboxes", "Dependency preparation is part of
  Delivery", "Each Task is part of a Plan", "our Brief is the same concept as the Spec in
  the Website project"); one unaccepted note said "Federation is part of Distribution"; a
  second project, Website, held the starter terms.
- **Runs.** 9 learning runs (5 applied, 2 no change, 1 stale, 1 expired by the bug below) and 1 review run. The vocabulary grew from 21 to 28 terms
  (Thread owner, Delivery sandbox, Size step-up, Agent connection and others from the
  comments). Relations: 1 `kind_of`, 3 `part_of`, 1 `same_as_in` (Brief to the Website
  project's Spec), each from one person's sentence. "Federation part of Distribution" was
  held as `agent_only`. No relation came from a shared starter name.
- **Instruction.** The founder typed to Chief in Studio how to write about a Delivery
  sandbox; Chief recorded it on the term (`correct`, the person's message as source) and the
  term page shows it under When writing. The same request sent as an MCP ask had no typed
  message behind it and was refused; it now returns the queued result.
- **Retirement.** With Foundations' only change backdated 100 days (no anchors, no
  mentions), the review run retired it; `read vocabulary/changes` shows "Foundations was
  retired: nobody used it in 90 days and no code it names exists" with
  `retired.why = unused_90_days`, and status `convergence.retired` counts it.
- **Findings fixed during the run.** The feed's operation check (migration 0095) refused a
  `relate` entry, so the first relation run failed and its lease expired; a relation is now
  a `revise` entry carrying it. A run saw two other projects with a Spec and proposed no
  change; `otherProjects` now carries each project's name. A first review run marked the
  quiet term reviewed; the run instruction now says to retire it.

## LEARN-10 first day on Foundry: lessons served, never cited

Read-only from Studio's database on Foundry, 25 Nov to 1 Dec 2026, with the queries in
[lesson-use-measure.sql](lesson-use-measure.sql). This is the baseline for the change that
serves a lesson only when its own words match the work (every such lesson, best first, the
strongest 3 in full and the rest by one line, no count cap), searches the lessons when a
command fails, and names the lessons applied on each change.

- **Served.** 264 lessons to 33 delivery threads and 120 to 14 local sessions' threads.
  Every thread got exactly 8, the cap; two local threads got 15 over two reads.
- **Why chosen.** 252 of 264 delivered lessons came from a key the request merely spelled
  out (`threads` 98, `delivery-sandboxes` 43, `studio` 42, `delivery` 20), 12 from the
  scope's own keys and none from the lesson's own words. The 12 bindings after the fix of
  1 Dec were the same.
- **Used.** Opened: 0 by deliveries (the task carries the text, so they need not open it),
  7 by local sessions on 5 threads. Cited: 0.
- **Worth a look.** 27 lessons: 25 never used (the cargo dev stack-overflow lesson on 22
  threads, the Kata symlink lesson on 19) and 2 for failures (2 of 3 threads each).
- **Missed.** Thread comments named the exact symptom of a lesson the thread was not
  served: SQLite "database is locked" on two gateway threads, a deadlock on "Studio tests
  in sandbox", `required_overflow` on an oss-verdict thread. Only 26 of 77 threads active
  after the measure went live were served any lesson.

Run the same queries 7 days after the change is live and compare: lessons per thread (a
spread from 0 up, not always 8), `request` matches, cited threads, whether lessons listed by
one line are opened or cited, and the `never_used` count.
