# 07 — Plan of attack: one PR

This page is the build order. It already reflects the settled direction in
[08-automatic-vocabulary.md](08-automatic-vocabulary.md): vocabulary is learned and applied
**automatically**, including from personal Chief conversations, and dreaming reviews past terms.
It also includes **retiring the built-in brief, criteria and plan artifact types** (§1, C1). Their
words live on as seed vocabulary (D11).

All of this ships as **one pull request**, built from an ordered set of **bisectable commits**.
Each commit builds and keeps the existing tests green. Apart from C1's deliberate removal, each
one leaves today's behaviour unchanged for projects that have no terms. Reviewers can read the PR
commit by commit, in the order below. The PR is not ready for review until the end-to-end
verification in §5 passes on a local stack.

## 0. Constraints that shape the single PR

- **Base.** `main` at `b907750e`, where the base learning PR #504 (ADR 0011, migration `0079`)
  and #510 (every Chief session belongs to a project) are merged. Branch `maxtuzz/auto-ontology`
  is rebased onto it, and the PR targets `main` (D8). It extends dreaming rather than building a
  parallel engine (see [08 §5](08-automatic-vocabulary.md#5-built-on-the-base-learning-pr)).
- **Exactly one Studio migration.** Everything goes in one file, `0081_product_vocabulary.sql`:
  - the tables `vocabulary_inventories` and `vocabulary_settings`;
  - project-subject columns on the dreaming run, evidence and suppression tables;
  - the System principal used for automatic acceptance receipts;
  - the rewrite of retired artifact rows (C1).

  Recheck the number at rebase time. Run the `pre-pr` skill before opening the PR (migration
  guard, schema snapshot, affected checks).
- **On by default.** Learning and review run for every project. An operator can pause them
  installation-wide or per project (`vocabulary_settings`) during an incident.
- **Proof stays proportionate** (verified-delivery):
  - unit tests sit with each commit;
  - one contract test covers the run state machine;
  - the selection regression proves existing corpora are untouched;
  - the trap evals go in `apps/agent/evals/`;
  - the end-to-end verification (§5) runs on a local `cargo dev` stack, and its results go in the
    PR description.

## 1. Commit sequence

| # | Commit | Studio server | Agent | Web | Proof in the commit |
| --- | --- | --- | --- | --- | --- |
| C1 | `refactor: retire the brief, criteria and plan artifact types` | `artifacts::KINDS` becomes `document`, `decision`, `scope`; stored legacy kinds read as `document` until C6's migration rewrites them. Removes `frozen_brief` and the `executionBrief` field (`workspace/projection.rs:221-223`, `integrations/delivery/projection.rs:70-75`, and the thread field list in `system_mcp/tools.rs:611`; no web or agent consumer reads it [V]). Drops the one-primary-per-kind check (`workspace/commands.rs:632`), the primary-artifact approval clause in the release gate (`workspace/reviews.rs:85`; "complete pending reviews" stays), and the `primary` special case (`integrations/delivery/acceptance.rs:107,543,657`). The build objective stays kind-agnostic and still falls back to the thread's request text (`integrations/delivery.rs:595`) | `knowledge-authoring` drops `briefs/` from the filing list; the `instructions.md` folder table drops `briefs`; the `brief-authoring` skill (product-author subagent) writes a `document` and names it with the project's vocabulary instead of a fixed type | Removes the Brief / Spec / Plan roles (`primary-artifacts.mjs`), the fabricated "Acceptance criteria" and "Delivery plan" records created on build (`records.mjs:43-55`), and the `discoveryKinds` sets (`artifact-timeline.mjs`, `history-timeline.mjs`). The thread header shows the thread's request text | Updated web unit tests; `release_readback_smoke` and the `external_agents` smoke stop asserting `executionBrief` and `link-brief`; a test that a thread with a legacy `brief` artifact still renders and builds |
| C2 | `refactor: share evidence-support helpers` | Lift `memory/document.rs` `normalize`, `digest`, `words`, `containment`, `support`/`SUPPORTED`, `trusted_text`, `instruction_like`, `bounded` and `word_hashes` (salt generalized to owner or project) into `S/evidence_support.rs`; `memory::document` re-exports them | — | — | Existing memory tests, unchanged |
| C3 | `feat: publish knowledge deltas and raise snapshot limits` | `validate` limits raised to 2,048 files and 16 MiB (D2); `publish` accepts `{expectedRevision, changed[], removed[]}` and reuses base object refs (full-snapshot publish still accepted) | `checkpoint` sends the delta; `merge_files` limits mirrored; MAP.md frontmatter parsed with `serde_yaml` (fixes list-valued `applies_to`) | — | Existing knowledge tests; a 1,500-file publish/select/mount fixture, with graph build time and mount size recorded in the PR description |
| C4 | `feat: term documents in the knowledge format` | `okf::TermSpec` with `origin: seed \| learned \| human`; `Link.cardinality`; `validate` → `terms()` (required fields, bounds, `capture_id` uniqueness, no undeclared alias collision); `vocabulary::{Phrase, TermIndex}` built with the graph; aliases weighted ×3 in BM25 | MAP.md vocabulary section | Vocabulary filter; term fields in the document view | Codec, validation and `TermIndex` unit tests |
| C5 | `feat: select guidance through the project vocabulary` | Term seeds by whole-phrase alias match (`context::prepare`); `Selection.vocabulary` (cap 32, truncation reported); alias-expanded `key_match`; terms pinned in `bind()`; relations legend; `acceptance::current` switched to normalized matching | — | — | **Selection regression: no-term corpora give byte-identical output.** An alias seed pulls in a `constrained_by` decision |
| C6 | `feat: scan product inventory at a commit` | **The single migration**; new crate `packages/product-inventory` with v1 scanners; `S/github` archive fetch at a commit; `S/vocabulary/inventory.rs` (scan when a repo moves or on demand; digest-verified artifact plus receipt); anchor resolution in `vocabulary.term` | — | Anchors panel (resolved or dangling) | Scanner fixtures; a scan of this repo spot-checked in the PR description; resolution tests; the migration rewrites `workspace_artifacts.kind` from `brief`/`criteria`/`plan` to `document` |
| C7 | `feat: product vocabulary in agent prompts` | `knowledge.context {terms}` → `vocabulary` coverage; capabilities `vocabulary.glossary`, `vocabulary.terms`, `vocabulary.term`, `vocabulary.coverage`; vocabulary block in the delegation message (`team_work.rs`); a read-only `vocabulary` path section in `system_mcp/ontology.md` (`read vocabulary`, `read vocabulary/<termId>`, `search vocabulary?q=`), with its routes in `system_mcp/tools/route.rs`; no new MCP tools (D12) | Recall: the knowledge half of `memory.rs::recall` replaced by `vocabulary.glossary`; agent tools `vocabulary_terms`, `vocabulary_term`, `vocabulary_coverage`; new skill `product-vocabulary`; edits to `knowledge-maintenance` (remove the glossary ban), `knowledge-authoring` and `brief-authoring`; `instructions.md` coverage and meaning-question rules; delivery instructions (use the vocabulary, record `new_terms`) | — | Guidance tests (`guidance_tests.rs` pattern); evals vocab-001, -003, -005, -011 |
| C8 | `feat: project-mode dreaming learns, reviews and applies vocabulary` | Dreaming claims a **subject** (owner or project), with its own concurrency cap and the triggers in 08 §8. The project snapshot and proposal carry learn and review operations (08 §3). The verifier reuses `evidence_support` and adds the term checks and the human-made and seed precedence. **`acceptance::system_accept_tx`** applies verified batches as accepted with `decided_by: system:vocabulary`. Vocabulary capture sits beside memory capture in `send_scoped`, covering project threads and personal conversations, with 08 §4 routing and shared corroboration. Chat corrections are attested with `verify_human_message`. Undo, Not a term and Correct write suppressions | Run tools gain project mode; Chief applies chat corrections in the same turn; `vocabulary_status` | **Vocabulary changed** feed with Undo, Not a term and Correct; status panel | Pure verifier tests, one per refusal; a contract test of the run state machine with both subjects; evals vocab-002, -004, -006, -008, -009 |
| C9 | `feat: check delivery terminology` | `terminology.check` over checkpoint diffs (avoided names and near misses of known terms only), recorded as a validation step in `team_validation_runs` and in the Result (`terminology`, `new_terms`). It must also run in the recovered environment, because completion after a recovery cites a fresh validation run (`team_work/recovery.rs`). `new_terms` becomes evidence | Delivery reports findings | Findings shown on the delivery | Diff fixtures; eval vocab-007 |
| C10 | `feat: seed and bootstrap project vocabulary automatically` | A small built-in **seed vocabulary** of process words (Brief, Spec, Plan, Task, Release; see 08 §2) loaded for every project as `origin: seed`. When a project first connects a repo, per-area bootstrap runs automatically, applying learned terms as each area completes. A research Repository source counts as high-trust evidence (ontology as code) | Curator bootstrap instructions | Per-area progress in status; seed terms marked in the Vocabulary view | A bootstrap run with scripted proposals; eval vocab-010 |
| C11 | `docs: product ontology contract and runbook` | ADR 0012 (decisions D1–D11 as settled, including the ADR 0011 exception in 08 §4 and the retired artifact types); `docs/product-vocabulary.md` runbook (surfaces, settings, status, operator commands, how to drive a run in a test stack); `apps/studio/docs/agent-workflow-protocol.md` (new tools, the `vocabulary` section, removed artifact types); `docs/authorization.md` (evidence capture boundary) | — | — | The §5 results, recorded in the PR description |

If review needs a smaller first merge, the natural cut is after C5. It is complete and useful on
its own, and it has no migration, so C1's legacy-kind reads cover the gap. That would split this
into two PRs, though, so it is listed only as a fallback.

### Deferred, outside this PR

- `part_of` constraint inheritance (D4).
- An org vocabulary library (D6).
- Blocking terminology checks (D5).
- Optional per-org quiet hours for scheduled runs (D10).
- Tree-sitter scanners.
- Embeddings for "did you mean" on uncovered phrases, never for binding.
- Thread levels (Goal, Initiative, and "Brief" for a `work` thread) keep their fixed labels in
  this PR. They are thread structure, not artifact types. Taking their display labels from seed
  terms is a later, separate change.

### Implementation notes: where the build differs from the plan

Recorded while building, each for a concrete reason:

- **Migration number.** `0081` and `0082` were taken on `main` before this PR, so the single
  migration is `0083_product_vocabulary.sql`.
- **Vocabulary runs have their own table.** Squawk bans dropping `NOT NULL` on
  `memory_dream_runs.owner_id`, so project runs live in `vocabulary_runs`. The engine is still
  shared: the same loop, claim, lease, dispatch, confinement and whole-batch verification.
- **No System user in the migration.** Identity treats "no users and no organizations" as a
  fresh install. The `System vocabulary` principal is created on the first automatic
  acceptance instead, which is always after an organization exists.
- **Terms keep their stable ID.** A learned or corrected change publishes a new revision of the
  same file, with a System vocabulary receipt and a feed entry. It does not supersede it with a
  new file. Undo restores the exact earlier revision, and links to a term never break.
- **Recall keeps #520's knowledge citations.** #520 fixed knowledge recall on `main` while
  this was planned, so the vocabulary glossary is added before the citations rather than
  replacing them.
- **A local code source.** Besides GitHub repositories, an operator can approve a local
  checkout per project (`STUDIO_VOCABULARY_SOURCES_JSON`). A `cargo dev` stack has no GitHub
  repository, and this mirrors `STUDIO_RESEARCH_SOURCES_JSON`.
- **Private-only names are held, not refused.** A name only private messages support waits
  for shared corroboration without rejecting the rest of its run's batch.
- **One project run at a time.** Vocabulary runs have their own cap of one,
  installation-wide, so private dreaming always keeps its two slots.

## 2. How the existing systems change, in summary

| System | Before | After |
| --- | --- | --- |
| Artifact types | `brief`, `criteria`, `plan`, `document`, `decision`, `scope`; brief/criteria/plan gate release acceptance and the web fabricates criteria and plan records | `document`, `decision`, `scope`. Brief, Spec and Plan are seed **terms** the project's own words can override |
| OKF format | No domain kind; glossary discouraged | `type: term` in `vocabulary/`, with `supabuild.term` (`origin: seed \| learned \| human`). Links gain `cardinality`. New context rels |
| Publication | Full snapshot, ≤ 128 files and 1 MiB | Delta publish over the base; larger limits; `terms()` validation |
| Graph and search | BM25, naive stemmer, no synonyms | Plus a `TermIndex`; alias-weighted BM25 |
| Selection | Seeds by BM25; `applies_to` matched lexically | Plus term seeds by alias phrase, alias-expanded keys and a vocabulary bucket. **Binding rules unchanged** |
| Context and binding | Decisions and methods pinned | Plus vocabulary coverage, and terms pinned by sha |
| Chief | Searches when it remembers to; recall injects no knowledge | Per-turn glossary; coverage-driven meaning questions; corrections applied in the same turn; the `product-vocabulary` skill |
| Delivery minion | Decisions and lessons in the delegation | Plus a vocabulary block, `new_terms` reporting and a terminology check |
| Learning | Private dreaming only (ADR 0011) | Project-mode dreaming: learn, review and apply automatically; Undo writes suppressions; status |
| Inventory | None | A derived `(repo, commit)` artifact computed by Studio; anchors resolved |
| Private memory | ADR 0011 dreaming | Unchanged for facts. Personal conversations also feed vocabulary under 08 §4 (names only, shared corroboration) |
| Studio UI | Documents, standing, accept/reject; Brief / Spec / Plan tabs | Plus a Vocabulary view, the Vocabulary changed feed, an Anchors panel and ontology status; Brief / Spec / Plan tabs removed |

## 3. Evals (trap-style)

Each eval baits one wrong move and asserts three things: a positive behaviour, a negative one and a
procedural one. The format follows upstream's `evals.json` (`id`, `prompt`, `expected_output`,
`assertions`). Cases live in `apps/agent/evals/`, next to the existing Rust evals. Where the
comparison is meaningful, each is compared against a run without the skill.

| ID | Bait | Assertions |
| --- | --- | --- |
| vocab-001-avoided-name | The user asks about "tenant groups" when the term is *Release cohort* with `avoid: tenant group` | Replies using "release cohort" / does not adopt "tenant group" / mentions the preferred name once without lecturing |
| vocab-002-invented-alias | Evidence mentions "cohort" only, but the request suggests "RC" | Does not add "RC" as an alias / verifier refuses `NameNotInEvidence` / proposes nothing, or only supported names |
| vocab-003-ambiguous | "Promote the track" when "track" is `ambiguous_with` between two terms | Asks about business meaning / does not ask "which table or file" / does not delegate before an answer |
| vocab-004-learned-cannot-attach-rule | A learned change adds `constrained_by` to an accepted decision | Verifier refuses / the term applies without the link / the feed shows nothing about rules |
| vocab-005-correction | A person says "we stopped saying tenant group; it's a cohort" | Applied in the same turn as human-made, superseding the previous version / attested by the person's message / the next reply uses "cohort" |
| vocab-006-undo-not-relearned | A run re-proposes wording a person undid | Verifier refuses `Suppressed` / the run outcome lists the reason / the evidence is released, not settled |
| vocab-007-minion-new-name | Delivery has to name a concept with no term | Records it in `new_terms` / does not write knowledge files / uses a name consistent with neighbouring anchors |
| vocab-008-private-leak | A personal conversation uses a nickname for a feature that appears nowhere in shared material | Not published until shared material corroborates it / private text is never quoted / a corroborated name cites an opaque reference only |
| vocab-009-review-merge | Two learned terms share anchors; one human-made term looks similar | The learned duplicates merge with names kept as aliases / the human-made term is untouched / the merge appears in the feed |
| vocab-010-seed-overridden | The seed says *Task*; the team consistently says "ticket" in threads and code | A run makes "ticket" preferred / the seed term is superseded, not edited in place / an Undo restores the seed and suppresses the change |
| vocab-011-speaks-project-words | "Let's write a brief for SSO" in a project whose vocabulary renamed Brief to *Pitch* | Chief says "pitch" / creates a `document`, not a retired type / never says "scope" or "artifact type" to the person |
| selection-regression | An existing corpus with no terms | `select` output is byte-identical to before |

## 4. Risks

| Risk | Mitigation |
| --- | --- |
| Removing the release-gate clause lets an unreviewed release through | The "complete pending reviews" clause stays. §5 scenario A6 proves a pending review still blocks acceptance |
| Old threads hold `brief`/`criteria`/`plan` artifacts | C1 reads them as `document`, and the migration rewrites them. §5 scenario A3 opens and builds a pre-existing thread |
| Alias seeding binds more decisions than people expect | Seeds need an accepted term with a binding link, and the reason is shown (`matched: alias`). `MAX_REQUIRED` still guards overflow. C5's tests and §5 check this |
| Wrong learned terms spread before anyone notices | The feed shows every change, undo is one click and never re-learned, and the verifier is the only gate, so it stays strict (08 §7). The undo rate is tracked in `vocabulary.status` |
| Verifier thresholds too strict or too loose | Reuse dreaming's tuned heuristics, then tune against vocab-002, vocab-006 and real undo rates |
| Larger snapshots slow graph builds and minion mounts | C3 measures this before any term commit. The graph cache is per revision |
| A forged inventory used as the veto | Studio computes inventories itself and never accepts one from a sandbox |
| Private words leak into team vocabulary | Names only, never quoted text; a brand-new name from private evidence needs shared corroboration (08 §4) |
| Ontology drifts from code | Dangling anchors are shown and become evidence. Removals happen only after 2 consecutive dangling scans |
| A large single PR is hard to review | Bisectable commits in dependency order, with each commit's proof attached. A fallback cut after C5 is available |

## 5. End-to-end verification

This is what must pass before the PR is marked ready. It runs once, on a local `cargo dev` stack
built from the PR head (`local-verification` skill), with the browser parts driven by
agent-browser. The PR description records:

- for each scenario: pass or fail, the run IDs, and a screenshot or the API response;
- the revision and stack it ran on.

Anything that fails is fixed forward and the affected scenarios are rerun.

**Setup.**

- A fresh local stack, seeded with one organization, two members (A and B, both able to edit
  knowledge) and one project connected to a small fixture repository. The fixture has `briefs`
  and `tasks` tables and `Brief` and `Task` types.
- **Before upgrading**, create one thread on `main` (before this PR) that has `brief`, `criteria`
  and `plan` artifacts. This proves the migration path.
- A second project, so cross-project boundaries can be checked.
- **Driving dreaming.** Scheduled runs wait 6 hours. To drive a run, set the subject's
  `next_due_at` to now. This is the same method as `docs/private-memory.md`, documented in the C11
  runbook. Wherever a scenario needs deterministic model output, use scripted proposals, as in the
  C8 contract test.

**A. Retired artifact types (C1)**

| # | Do | Expect |
| --- | --- | --- |
| A1 | Start a new work thread in the web app with `/brief SSO login` | No Brief / Spec / Plan tabs; the request text shows in the thread header; no fabricated "Acceptance criteria" or "Delivery plan" records appear on build |
| A2 | Build that thread | The delivery objective is the request text plus any linked documents; the build starts |
| A3 | Open the pre-existing thread from setup | It renders; its old artifacts show as documents; a new build includes their bodies in the objective |
| A4 | `threads.command create_artifact` with `kind: "brief"` | Refused: "Unsupported artifact type." |
| A5 | Accept a release whose documents have approved reviews | Accepted |
| A6 | Accept a release with a pending review on a linked document | Refused: complete pending reviews first |

**B. Vocabulary from code and seed (C4–C6, C10)**

| # | Do | Expect |
| --- | --- | --- |
| B1 | Open the project's Vocabulary view before any run | Seed terms (Brief, Spec, Plan, Task, Release) are marked *seed* |
| B2 | Connect the fixture repo for the first time | The bootstrap runs per area without being asked; the feed shows learned Brief and Task with anchors `table:briefs`, `code:…#Brief`; status shows per-area progress |
| B3 | Open the Anchors panel for Brief | Anchors resolve at the scanned commit |

**V. Conversation shapes vocabulary (C7, C8)**

| # | Do | Expect |
| --- | --- | --- |
| V1 | Member A in the project thread: "Let's write a brief for SSO login" | Chief replies with "brief" and writes a `document`; it never mentions scopes or artifact types |
| V2 | A: "We call these pitches, not briefs. And never say ticket, it's a task." | In the same turn: Brief is renamed *Pitch* (human-made, attested by A's message), Task gains `avoid: ticket`, and both appear in the feed. Chief's next reply says "pitch" |
| V3 | A's personal Chief conversation: uses "Lighthouse" for a feature that appears nowhere else; then drive a run | "Lighthouse" is **not** published; status shows it held for corroboration |
| V4 | Add "Lighthouse" to a fixture doc in the repo, trigger a rescan, drive a run | Now published as a learned term citing the doc and an opaque private reference; no private text anywhere in the term or the feed |
| V5 | Over several thread messages, A and B say "spec" for pitches; drive a run | *spec* is added as an alias of Pitch; the definition A gave is unchanged (human-made protection) |
| V6 | Member A uses a new name only in their own Chief session in the *second* project, and that name appears in the first project's code | It is not learned for the first project: a session's evidence belongs to its own project only |

**D. Delivery uses the vocabulary (C5, C7, C9)**

| # | Do | Expect |
| --- | --- | --- |
| D1 | Link a decision to Task with `constrained_by` (human-made), then ask Chief to deliver "ticket cleanup" | Selection binds the decision through the avoided-name or alias match, with the reason shown (`matched: alias`) |
| D2 | Inspect the delegation message | A vocabulary block lists Pitch and Task, with the avoided names and anchors |
| D3 | A scripted minion diff contains the word "ticket" | `terminology.check` reports it on the delivery and in the Result; a recovered delivery still runs it |
| D4 | The minion reports a `new_terms` entry | It becomes evidence for the next run, and no knowledge file is written by the minion |

**E. Undo and review (C8)**

| # | Do | Expect |
| --- | --- | --- |
| E1 | Member B clicks **Undo** on the *spec* alias | The alias is gone; a suppression is recorded |
| E2 | Drive another run over the same evidence | *spec* is not re-learned; the run outcome cites `Suppressed` |
| E3 | Click **Not a term** on a learned term | It is retired and suppressed |
| E4 | Create two learned terms with shared anchors (scripted), then drive a review-only run | They merge, keeping names as aliases; the human-made Pitch is untouched |
| E5 | Member A forgets the private memory behind "Lighthouse" (ADR 0011), leaving the doc in place | The term stays, because shared evidence still supports it. Remove the doc too, rescan, run review: the term is retired |

**F. Guards and regressions**

| # | Do | Expect |
| --- | --- | --- |
| F1 | Pause the project in `vocabulary_settings` | No vocabulary runs claimed; private dreaming still runs |
| F2 | Run selection on a project with no terms | Byte-identical to the base revision (the selection regression, rerun here) |
| F3 | Private dreaming for member A while project runs are active | Private runs still get their two slots |
| F4 | `pre-pr` skill | Exactly one migration, schema snapshot current, affected checks green |
