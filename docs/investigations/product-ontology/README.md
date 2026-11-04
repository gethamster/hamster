# Product ontology: what we learn from NVIDIA auto-ontology, and how Supabuild changes

**Question.** NVIDIA published [auto-ontology](https://github.com/NVIDIA/auto-ontology). Upstream
calls it a context layer that "tells agents where data lives, what it means … and learns from
corrections". What should Supabuild take from it, in Rust, so that our agents adopt and maintain
the *customer's* product ontology and speak their language?

| Source | Revision examined |
| --- | --- |
| NVIDIA/auto-ontology | `cdaf61e1` (3 Nov 2026). Read only; nothing executed |
| oss-system (this repo) | `b907750e` (`main`, 4 Nov 2026). Branch `maxtuzz/auto-ontology` is rebased onto it. Started at `ccadfe9d` |
| Private memory | Merged to main as [#504](https://github.com/gethamster/oss-system/pull/504) (`41a6fdb0`, ADR 0011, migration `0079`). Earlier reads were at `77e2b30e` and `fd16ae83` on its branch |
| Changes on main since the first read that this plan depends on | **#510**: every Chief session belongs to a project, and a person's own sessions count as private to them for memory (`memory::own_session`). Dreaming is on for every member, with no enable step, and runs in a project sandbox. **#504 at merge**: no "run now"; explicit facts attested by support against the person's newest message. **System MCP**: six verb tools over paths, with the contract in `system_mcp/ontology.md` (the word "ontology" is taken; see D12). **Attachments** (`1c26136f`): migration `0080`, so ours is `0081` [V] |

Legend used throughout: **[V]** verified by reading code at those revisions. **[I]** inferred.
Nothing here has been prototyped yet.

## TL;DR

- **Auto-ontology claims far more than its code does.** Its certification is a set of decorative
  booleans that nothing reads at question time. It has no versioning, and "reconciliation" means
  renaming collisions with a suffix. Its "learn from corrections" feature is a slot hardcoded to
  `[]` (its usage score is hardcoded to `0.0`). Our OKF lifecycle already does what it only
  promises: accepted-only binding, immutable decided bytes, supersession, revision pins and human
  acceptance.
- **What it gets right, and what we take:**
  1. A **source-owned inventory tier** under a **curated meaning tier**, joined by typed anchors.
  2. An **evidence cascade**: the LLM picks only from supplied IDs and may abstain, then a
     data probe can veto the pick, then anything that fails is pruned.
  3. **Extraction-only aliases**: no invented synonyms.
  4. A deterministic **coverage / answerability** pre-flight with an `uncovered` list.
  5. An agent contract made of a read-only allow-listed tool surface, typed receipts, "a gap,
     never an invented operation", and trap evals.
- **The design.**
  - One new OKF kind, **`type: term`**, in `vocabulary/`: a preferred name, verbatim aliases,
    `avoid` names, a definition, and inventory anchors.
  - Domain rules stay **decisions** that `constrains` a term, and metrics stay **goals
    `Measure`**. The binding rules are **unchanged**.
  - Terms become selection **seeds** by alias match, so a request in the customer's words pulls in
    the customer's rules.
  - Chief gets a per-turn glossary and asks about meaning. The minion gets a vocabulary block, and
    its output is checked for avoided names.
- **The learning engine is ADR 0011's dreaming loop at project scope**: evidence → a leased run →
  the agent proposes once → **Rust verifies the whole batch** (names verbatim in the evidence,
  anchors resolved in a Studio-computed inventory, no silent collisions, no re-proposal of
  wording a person undid) → **applied automatically**. Nobody has to approve a term. People see a
  "vocabulary changed" feed and can **undo or correct** anything. An undone change is never
  re-learned. See [08-automatic-vocabulary.md](08-automatic-vocabulary.md).
- **It learns from everything people say to Chief**, including personal Chief conversations.
  Nothing private is quoted into the shared vocabulary, only names and short definitions that the
  verifier has checked.
- **Rules still need a person.** Learned terms change *what we call things*. They cannot attach or
  change the rules (decisions) that bind delivery.
- **Supabuild's own document types stay internal.** The built-in brief, criteria and plan
  artifact types are retired in the same PR. Brief, Spec, Plan and Task survive only as **seed
  terms**, which the project's own words override.
- **One PR, eleven bisectable commits, one migration**, branched from `main`:
  - C1 retires the brief, criteria and plan artifact types.
  - C2–C5 make agents speak a vocabulary.
  - C6 adds the inventory and the migration.
  - C7 puts the vocabulary into prompts.
  - C8 is the automatic learning and review loop.
  - C9–C10 add the terminology check, the seed vocabulary and bootstrap.
  - C11 adds docs.

  The PR is ready only when the end-to-end verification in
  [07 §5](07-plan-of-attack.md#5-end-to-end-verification) passes on a local stack. Learning is on
  for every project, with an operator pause switch.

## Reading order

1. [01-auto-ontology-teardown.md](01-auto-ontology-teardown.md): what upstream is; claimed vs real.
2. [02-lessons-and-transport.md](02-lessons-and-transport.md): every upstream pattern →
   adopt / adapt / reject, mapped to Supabuild.
3. [03-supabuild-today.md](03-supabuild-today.md): our knowledge, selection, learning and memory
   as they are, plus the invariants we keep.
4. [04-product-ontology-design.md](04-product-ontology-design.md): the term kind, inventory,
   selection and prompt surfaces, scale, and UI.
5. [05-learning-engine.md](05-learning-engine.md): the compile loop, verifier, corrections,
   bootstrap and status.
6. [06-rust-port.md](06-rust-port.md): modules, types and migrations.
7. [07-plan-of-attack.md](07-plan-of-attack.md): the single PR as a commit sequence, system-by-system changes, evals and risks.
8. [08-automatic-vocabulary.md](08-automatic-vocabulary.md): **settled direction.** Vocabulary is learned and applied automatically, including from personal Chief conversations. This file overrides the human-acceptance steps in 04, 05 and 07 wherever they differ.

Raw research notes with full citations are in [research/](research/).

## Decisions needed from you

| # | Decision | Recommendation |
| --- | --- | --- |
| D1 | Name of the kind and folder. Studio's parser already calls every parsed file a `Concept` (an internal struct name, never shown to people), so that name is taken | `type: term`, `vocabulary/` |
| D2 | How to scale past 128 files / 1 MiB | Raise the limits and publish deltas over the base (04 §6, option A), in commit C3 |
| D3 | Where the inventory is computed | Studio, from a GitHub archive at the commit. Never trust a sandbox-submitted inventory, because it is the verifier's veto |
| D4 | Should `part_of` inherit a parent's constraints? | Not in v1. Revisit with data |
| D5 | Should the terminology check ever block delivery? | Report only in v1. Decide from the avoided-name hit rate |
| D6 | Org-wide vocabulary shared across a customer's products | Not needed for v1. Since #510 every personal Chief session belongs to a project, so its evidence has a home ([08 §4](08-automatic-vocabulary.md#4-personal-conversations)). An org-level vocabulary is a later addition for customers with several products |
| D7 | What the loop learns from | **Settled:** human messages to Chief in project threads *and* personal conversations, plus code, docs and answered questions. On by default; there is an operator pause switch |
| D9 | Does a person have to accept learned terms? | **Settled: no.** Learned terms apply automatically; people undo or correct. Rules (decisions) still need a person. See [08](08-automatic-vocabulary.md) |
| D8 | Sequencing against the memory work | **Settled:** #504 and #510 are merged. The PR branches from `main` and targets `main`. Our migration is `0081`. The reconciliation is in [03 §5.1](03-supabuild-today.md#51-reconciliation-with-the-memory-branch) |
| D11 | Supabuild's built-in brief, criteria and plan artifact types | **Settled: retire them in this PR** (07 C1). Nothing creates them on purpose any more, but they still gate releases and feed `executionBrief`. Their words become seed terms (`origin: seed`) that learning and people override (08 §2) |
| D10 | When project dreaming runs | Same timer as the base (every 6 hours with new evidence), plus event triggers, with its own concurrency cap. Optional per-org quiet hours are still open. See [08 §8](08-automatic-vocabulary.md#8-when-project-dreaming-runs) |
| D12 | Naming in code | **Settled: `vocabulary`, never `ontology`.** "Ontology" already names the System MCP's API contract (`system://ontology`, `read /`). Capabilities are `vocabulary.*`, tables `vocabulary_*`, the module `S/vocabulary/`, and the MCP surface is a `vocabulary` section in `ontology.md`. "Product ontology" stays only as the name of this investigation |
