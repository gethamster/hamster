# 05 — The learning engine: ontology compilation as project-scoped dreaming

> **Settled after this draft:** vocabulary is learned and applied **automatically**, including from personal Chief conversations, and dreaming reviews past terms. Where this page describes a person accepting or rejecting terms, [08-automatic-vocabulary.md](08-automatic-vocabulary.md) overrides it.

The private-memory branch (ADR 0011) already built the right loop: evidence, then a leased run,
then the agent proposes once, then Rust verifies the whole batch, then one atomic apply, then
suppression of what a person rejected. The ontology engine is **the same loop at project scope**.
Its output is *proposed* OKF terms rather than private facts, and its acceptance gate is the
existing human `decide_tx`.

Upstream's "learning" is just a slot that is always empty. Ours has to be a working loop with
receipts.

## 1. The loop

```
 evidence sources (project audience only)        Studio background loop                    system-agent (curator)
 ──────────────────────────────────────          ───────────────────────                   ─────────────────────
 inventory scan @ new commit  ─┐
 OKF changes since last run   ─┤  vocabulary_evidence  ── tick: claim 1 project,  ──dispatch──► run conversation
 thread human messages        ─┼─►  (excerpt, digest,      lease ≤ 40 items @                 vocabulary.dream_snapshot
 team_questions answers       ─┤     ref, expiry)          head revision + inventory id       vocabulary.dream_propose (once)
 decision notes / rejections  ─┤                                       ▲                                │
 Result.new_terms (minion)    ─┤                                       │                                ▼
 research sources (docs/API)  ─┘                         verify whole batch (Rust, deterministic) ◄─────┘
                                                               │ ok                    │ any item invalid
                                                               ▼                       ▼
                                          apply_system_tx: proposed term files    rejected (attempt++), evidence released
                                          + settle evidence, one transaction      stale → requeue, reschedule
                                          + propose_knowledge to review thread    no_change → settle
                                                               │
                                                               ▼
                                          human decide_tx per file (accept / reject)
                                                               │ reject
                                                               ▼
                                          vocabulary_suppressions (digest, word hashes, evidence refs)
```

## 2. Evidence

| Source | Captured when | Excerpt | Notes |
| --- | --- | --- | --- |
| Inventory scan | A project repo moves (GitHub webhook or delivery checkpoint) | an **inventory delta**: new or removed anchors, new frequent identifier tokens | Derived artifact; the evidence item references it by `inventory:{repo}@{commit}` |
| OKF changes | Each publication | changed scopes, documents, decisions, features and results (title plus first ~2,000 characters) | Already project knowledge |
| Thread human messages | Messages in **project-audience** threads | ≤ 2,000 characters, human-sourced only | Same filter as ADR 0011, from a sibling call next to `memory::evidence::capture_message` in `send_scoped`: no system-sourced, forwarded or external-agent messages. Capture never fails the send. Private conversations are **never** captured here |
| `team_questions` answers | When answered | the question and its answer | Often contains "by X we mean Y" |
| Decision notes and rejections | `decide_tx` | `decision_note` and `rationale` | Rejections also create suppressions (§4) |
| `Result.new_terms` | Delivery completion | the names the minion had to invent | The minion stays read-only; this is just evidence |
| Research sources | Operator configured (`STUDIO_RESEARCH_SOURCES_JSON`) | doc sections and OpenAPI operation summaries | "Content never supplies authority" (`research.rs:1`) |

Bounds follow ADR 0011 unless measurement says otherwise: at most 500 pending items per project,
30-day expiry, and overflow counted and reported. Excerpts are cleared once their item is settled.

## 3. Run mechanics (deliberately the dreaming state machine)

- **Loop**: the compile `tick` runs on its own background task, the way dreaming does
  (`dreaming::run`, spawned at `main.rs:145` in PR #504), not inside team dispatch.
- **Claim**: one active run per project, with a cap separate from private dreaming's two slots.
  The most overdue project goes first. There is no manual "run now", because the base PR removed
  it; when runs happen is in [08 §8](08-automatic-vocabulary.md#8-when-project-dreaming-runs). A run leases ≤ 40 items for 15 minutes against the exact
  knowledge head revision, the inventory ID, and the suppression sequence.
- **Dispatch**: `conversations::send_system` sends a System-sourced instruction (never captured
  as evidence) to a dedicated `vocabulary-dream:<project>` conversation
  on the project's execution route of `system-agent`, handled by the knowledge-curator with the
  `product-vocabulary` skill.
- **Snapshot** (`vocabulary.dream_snapshot`) returns:
  - the current terms in compact form (`id`, `version sha`, `preferred`, `aliases`, `avoid`,
    `status`, `anchors` with resolution);
  - the leased evidence excerpts;
  - **candidate anchors**: inventory anchors relevant to the evidence, capped. This lets the LLM
    pick from IDs it was given, which is upstream's rule;
  - the suppression count.
- **Propose** (`vocabulary.dream_propose`, called once per run) accepts one of:
  - `CreateTerm { preferred, aliases, avoid, definition, identity?, states?, represents[], links[], evidence[] }`
  - `ReviseTerm { target, expected_sha, set|add|remove fields…, evidence[] }`. This writes a
    **new proposed file that `supersedes` the target**. It never edits the target's bytes.
  - `DeclareAmbiguity { terms[2], phrase, evidence[] }`
  - `NoChange { reason }`

## 4. The verifier

The verifier is the heart of the engine: Rust, deterministic, and it refuses the whole batch if
any item fails. Each check has an error string, and the run outcome lists every reason, as
`dreaming::verify` does.

| # | Check | Upstream lesson it encodes |
| --- | --- | --- |
| 1 | Run, lease, calling conversation and project membership are current; the head revision, inventory ID and suppression sequence are unchanged (otherwise `stale`) | revision-bound decisions |
| 2 | Bounds: ≤ 20 operations per run; ≤ 3 KB per term; ≤ 10 aliases per term; aliases ≤ 64 characters | — |
| 3 | Every operation cites ≥ 1 evidence ID **leased to this run** | provenance on every row |
| 4 | **Extraction-only names.** Every new `preferred`, `alias` and `avoid.name` appears as a whole normalized phrase in the cited evidence text or in the inventory's identifier tokens | "Return verbatim … do NOT infer" |
| 5 | **Supported definition.** `support(definition, trusted_text(evidence)) ≥ SUPPORTED`, using the memory branch's `document::support` and its threshold. Tune it against evals | no speculation |
| 6 | **Anchors probe.** Every added `represents` anchor resolves in this run's inventory. Removing an anchor needs it to have dangled in ≥ 2 consecutive scans | the LLM picks; the data vetoes |
| 7 | **Picked, not invented.** Every added anchor is in the snapshot's candidate list | IDs must be ones we supplied |
| 7b | **Create vs revise.** A `CreateTerm` whose normalized preferred name equals an existing term is refused with "revise &lt;id&gt;". This is the same dedup-by-normalized-wording rule as lesson sharing (`memory/lessons.rs::share`) | no duplicates |
| 8 | **No silent collision.** A new alias or preferred name that equals a non-historical term's name is refused, unless the same batch declares `DeclareAmbiguity` or the operation is a `ReviseTerm` on that term | ambiguity is a record, not a rename |
| 9 | **Suppressed wording.** Refuse wording that matches a suppression on the same normalized digest, the 75% significant-word rule, or the same evidence lineage | sticky overrides (`pii_processed`) |
| 10 | **No authority claims.** Proposals carry no `status`, `decided_*`, `superseded_*` or binding links to *new* decisions. The compiler may add `constrained_by` only to decisions that are already accepted, and that is flagged for the reviewer | proposals never self-authorize |
| 11 | No instruction-shaped content in any text field (`document::instruction_like`) | injection |
| 12 | `ReviseTerm.expected_sha` equals the target's current content sha | edits reset trust |

**Apply** is one `apply_system_tx` publication with operation `ontology-compile:{run}`. It writes
proposed files only, settles the evidence in the same transaction, and records the run outcome.
Duplicate callbacks replay the stored outcome. A different proposal for a run that has already
settled is a conflict.

**Review.** Proposals are attached to a per-project "Vocabulary review" thread through the
existing `propose_knowledge`. A human accepts or rejects each file through `decide_tx`. **A
rejection writes a suppression** (digest, `word_hashes` salted with the project, evidence refs), so the compiler
cannot propose the same wording again from the same evidence. A rejected file also stays in the
bundle as `historical`, so it doubles as a durable record.

## 5. Interactive corrections (the fast path)

Not everything should wait for a compile run. When a person corrects vocabulary in a thread ("it's
a *cohort*, we stopped saying tenant group"):

1. Chief, following the `product-vocabulary` skill, drafts a `ReviseTerm` as an OKF proposal in
   `drafts/vocabulary/…`. It supersedes the accepted term and sets:
   - `capture_id`: deterministic, as `corr-{thread}-{event}`, the way `request_scope::Identity::of`
     derives IDs;
   - `source`: the event reference;
   - `avoid`: the corrected name, with the reason.
2. It checkpoints and calls `propose_knowledge` into the same thread, so the person who made the
   correction can accept it right there (if they hold `approve`).
3. The server-side `terms()` validation (a sibling of `lessons()`) enforces a non-empty `source`,
   `capture_id` uniqueness (as for lessons), the alias rules from §4 checks 2 and 8, and no
   undeclared collision.

Chief must not wait for acceptance to *use* the correction in the conversation. It may say "I'll
use *release cohort*; I've proposed updating the vocabulary". But delivery binds only the
accepted term.

## 6. Bootstrap

The first compile for a project has no vocabulary, and its batch must stay reviewable. Bootstrap
therefore runs **per area**: one run per top-level package or app directory in the inventory,
ordered by identifier frequency.

- Each run is bounded by the same 20 operations.
- The seed evidence is that area's inventory slice, plus the `features/` and decisions that
  mention it, plus any configured docs.
- Expect 5–15 runs for a mid-size repo. The reviewer accepts area by area.

Ontology as code is an alternative bootstrap. If the customer keeps a glossary in their repo
(`docs/glossary.md`, a `.supabuild/vocabulary/*.md` directory), configure it as a research
Repository source. The compiler treats it as **high-trust evidence**, but still produces only
proposals. Imports never carry approval (invariant 3).

## 7. Usage signal (ranking only)

For each revision, the derived index counts mentions of each accepted term across:

- accepted scopes and results from the last 90 days;
- delegation messages;
- thread human messages.

These counts **order** two things: the vocabulary block (04 §5.3) and glossary recall (04 §5.1).
They never select or bind.

The signal ships with a test that it changes the order. That test is the guard against
upstream's always-zero `_usage_score`.

## 8. Is the loop working? `vocabulary.status`

Modelled on `memory.dreaming status`:

- Evidence counts by state, overflow, expiry, capture failures.
- The last ten runs, with outcomes and reasons.
- The pending review count.
- Vocabulary health:
  - **coverage**: the mean `vocabulary.coverage` over delegations in the last 30 days;
  - **avoided-name hit rate** in delivery diffs (from `terminology.check`);
  - **correction rate**: accepted term revisions with a `capture_id`, per 30 days;
  - **dangling anchors**;
  - **acceptance rate** of compile proposals.

These metrics are the evidence for D5 (whether `terminology.check` should ever block) and for
tuning the verifier thresholds.

## 9. What is not automated, on purpose

- **Acceptance.** Always a human, one file at a time.
- **Binding.** A term binds nothing by itself. Only its links to *accepted* decisions bind, and
  only after a human accepts the term that carries the links.
- **Private evidence.** It enters team vocabulary only through the owner sharing a dreaming offer
  (04 §7).
