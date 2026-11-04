# 03 — Supabuild today: knowledge, learning, memory

Revisions read: oss-system `main` at `ccadfe9d`, and the memory branch
`maxtuzz/remember-forget-dreaming` (PR #504), first at `77e2b30e` and re-checked at `fd16ae83`.
Re-checked again on `main` at `b907750e`, after #504 merged (`41a6fdb0`) and #510 made every
Chief session belong to a project. Paths: `S/` = `apps/studio/server/src/`,
`A/` = `apps/agent/`. The full map with every citation is in
[research/ours-knowledge-map.md](research/ours-knowledge-map.md). This page keeps only what the
plan depends on.

Legend: **[V]** verified by reading code at that revision. **[I]** inferred.

## 1. Knowledge format: OKF plus the `supabuild` extension

- Each project's knowledge is a bundle of Markdown files with YAML frontmatter. `type` is required
  and free-form. Lifecycle, links and applicability live under `supabuild:`
  (`S/knowledge_files/okf.rs`) [V].
- `Status { Proposed, Accepted, Rejected, Superseded, Retired }`. Agents author only `proposed`.
  Humans decide an exact revision in Studio (`acceptance.rs::decide_tx`) [V].
- `Link { rel, target }`. Any `[a-z_-]{1,64}` rel parses (`okf.rs:181-187`), so **new relation
  types already parse, traverse and render with no codec change** [V].
- Naming collision to be aware of: in OKF and in our codec, **every document is a "concept"**
  (`okf::Concept`). A new domain kind must not also be called "Concept". This plan uses
  **`type: term`**.

## 2. Storage and publication

- Every publish is a **complete snapshot**: S3 object versions (versioning required, sha256
  verified on read) plus a JSON manifest. Postgres holds only `knowledge_file_heads`,
  `knowledge_file_publications` and the decision and proposal receipts (`mod.rs:1-2`,
  `storage.rs`) [V].
- Publication is compare-and-swap on `expectedRevision` and idempotent per
  `(project, actor, operation_id)` [V].
- **Hard limits: 1–128 files and ≤ 1 MiB per snapshot** (`mod.rs:75-79`), mirrored in the agent's
  `merge_files` [V]. A real product vocabulary will exceed this. See
  [04 §6](04-product-ontology-design.md#6-scale-the-128-file--1-mib-limit).
- `apply_system_tx` (`mod.rs:649-742`) is how System publishes without an agent working copy
  (completion results, request scopes, acceptance). It **skips `lifecycle_guard`**, so callers must
  only ever write `proposed` through it [V].

## 3. Derived graph, search and selection

- `graph.rs` rebuilds nodes, edges, backlinks, dangling targets and a BM25 index from one exact
  revision, cached per `(project, revision)` [V].
  - Tokenizer: a stop-word list plus a naive suffix stemmer.
  - **No synonyms and no domain lexicon** (`graph.rs:54-77`).
- `selection.rs` is **deterministic required-guidance selection** (ADR 0010) [V]:
  - Only `constrained_by` and `depends_on` (forward) and `constrains` (inverse) bind.
    `supersedes` is lifecycle; every other relation is context.
  - `applies_to` keys match **lexically**: equal to a key on one of the seeds, or every token of
    the key appears in the request (`key_match`, `selection.rs:110-123`).
  - Five public gap codes. `bind()` refuses delegation when `selection.complete` is false
    (`context.rs:378-380`).
- `context.rs::prepare` builds the seeds: explicit IDs, plus **every BM25-relevant accepted or
  reference non-decision, non-method document** (score ≥ 1.5 and ≥ 0.35 × the top score). So a
  `features/` document already becomes a seed by text relevance alone, and its binding links then
  apply [V].

## 4. Learning as it works on main

- The only capture mechanism is one paragraph in `A/agent/skills/knowledge-authoring/SKILL.md`. It
  tells Chief to write `lessons/*.md` with `type: Lesson`, `capture_id`, `source` and `applies_to`.
  The server checks only that those fields are present and that each `capture_id` is unique
  across the corpus (`mod.rs:133-159`) [V].
- Lessons and methods bind by scope (`okf::is_method_like`, `selection.rs:272-302`) [V].
- Delivery completion publishes a `type: Result` file (`S/team_work/completion.rs`). That is
  **evidence, not learning**; nothing mines it [V].
- Raw correction material exists but nothing reads it: `team_questions` answers, acceptance
  `rationale` / `decision_note`, thread events, and Results [V].

## 5. Private memory and dreaming (ADR 0011, merged in #504; sessions changed by #510)

What ADR 0011 changes [V, on `main` at `b907750e`]:

- **Private facts become OKF files** (`type: memory-fact`) at `memory/{org}/{owner}/facts/…`, with
  their own head, publication and index tables (`0079_private_memory_files.sql`, which also drops the
  legacy `intelligence_memory` table). This reuses the
  knowledge publication pattern.
- **Forgetting writes suppressions**: a normalized digest, owner-salted word hashes and evidence
  references. They are checked by every automated path, so the system cannot re-learn a fact the
  person told it to forget.
- **Dreaming** is the learning loop we want to generalize:
  1. A background `tick` claims one owner and leases up to 20 evidence items against the exact
     head revision and suppression sequence.
  2. It dispatches to an isolated `memory-dream:<project>` conversation in a project sandbox,
     confined to the two dreaming tools.
  3. The agent calls `dream_snapshot`, then `dream_propose`, once.
  4. **Rust verifies the whole batch.** Every item must cite this run's evidence, and the
     revision must be unchanged. At least 50% of the fact's significant words must appear in
     unquoted evidence. Instruction-shaped content, protected targets and suppressed or
     duplicate wording are refused.
  5. **One bad item rejects the whole batch.** Apply and settle happen in one transaction.
  6. `stale`, `no_change` and `rejected` each have defined outcomes.
- **Lesson offers**: a dream may propose up to 3 lessons. They become private offers, and only the
  owner can share one into a project. Sharing publishes it as a **proposed** OKF lesson through the
  knowledge path.
- Boundary: a person's own Chief sessions (panel, or Discovery asks from their MCP client) get
  their private facts, in any project. Thread work and automations, which other people share, get
  none.
- Still open on `main`: the knowledge-recall half of `A/src/memory.rs:213-220` reads
  `result["items"]`, but `knowledge.search` returns `results` (`retrieval.rs:116`) [V]. The
  ontology plan replaces this path (see [04 §5.1](04-product-ontology-design.md#51-chief-discovery)),
  so it doesn't need a separate fix.

### 5.1 Reconciliation with the memory branch

This section was checked against `main` at `b907750e` [V]. The vocabulary engine reuses these
pieces as they are, rather than building parallel ones.

Changes since the first read at `77e2b30e` that matter here:

- **Every Chief session belongs to a project (#510).** `conversations::ensure_internal` (`:395`)
  refuses a conversation with neither a project nor a thread. `memory::own_session`
  (`memory/mod.rs:67`) treats a session the person started (from the Chief panel, or a Discovery
  ask from their MCP client) as private to them for memory. Facts follow the person across
  projects. For vocabulary this removes the routing problem: a personal session's evidence
  belongs to that session's project (08 §4).
- **Dreaming is on for everyone and runs in a project sandbox.** There is no enable step, only a
  Studio off switch. A run is dispatched to an isolated `memory-dream:<project>` conversation in
  the project of its newest readable evidence. `dreaming::confine` (`dreaming.rs:51`) gives that
  conversation its two tools and nothing else. A person's first run is one cadence after their
  first captured message.
- **Dreaming does not yet review existing facts.** ADR 0011 lists a periodic review pass as a
  follow-up. The vocabulary review pass (08 §3) is the same idea for terms; build it so facts
  can use it later.
- **System MCP is six verbs over paths.** `create`, `read`, `update`, `delete`, `search` and
  `message`, with the whole contract in `system_mcp/ontology.md`. It says "the tools don't define
  types; `read /` lists the ones in use", which matches D11. New MCP surfaces are path sections
  in that file, not new tools (D12).

- **No manual trigger.** `memory.dreaming` now takes only `status`, `enable` and `disable`. The
  `requested_at` column and the run `trigger` column are gone, and the claim takes the most overdue
  owner. Dreaming runs on the timer only, so the plan's "run now" trigger is dropped (08 §8).
- **Explicit facts are attested by support.** `memory/mod.rs::verify_human_message` (`:317`) finds
  the person's newest typed, non-forwarded message itself. It accepts the fact if
  `document::support(fact, message) ≥ SUPPORTED`, ignoring quoted and fenced text. The agent can
  restate the person's words, but it can't add claims they didn't make. Vocabulary corrections in
  chat reuse this check (08 §2).

| Memory branch piece | Where it lives | How the ontology plan uses it |
| --- | --- | --- |
| Attestation of a fact the person stated (`Attestation::HumanMessage`) | `intelligence/memory/mod.rs::verify_human_message` (`:317`) | A chat correction ("it's a cohort, not a tenant group") becomes a **human-made** term only when this check passes against the person's message. Otherwise it is treated as learned and goes through the verifier |

| Memory branch piece | Where it lives | How the ontology plan uses it |
| --- | --- | --- |
| Text-support helpers: `normalize`, `digest`, `words`, `word_hashes(owner, …)`, `containment`, `support` with the `SUPPORTED` threshold, `trusted_text` (strips quoted and fenced material), `instruction_like`, `bounded` | `intelligence/memory/document.rs:152-307` | Lifted into a shared module and used by the compile verifier (05 §4). `word_hashes` is salted with the **owner** today; the ontology suppressions need the same function salted with the **project** |
| Batch verifier shape: a list of reasons, one bad item rejects all | `intelligence/memory/dreaming.rs::verify` (`:655`), `wording` / `check_wording` (`:901-931`) | The ontology `verify` follows the same shape. It is a separate function because the operations differ |
| Evidence capture hook | `integrations/conversations.rs::send_scoped` calls `memory::evidence::capture_message` after a successful human-sourced send with no forwarded provenance (`:670`); capture never fails the send and counts its failures | Ontology capture sits **next to** this call. It captures project threads and the person's own Chief sessions (08 §4). It uses the same never-fail, count-failures rule |
| System-authored run messages | `conversations::send_system` (source kind `system`, so the message can never become evidence) | Used to dispatch vocabulary runs into an isolated, confined `vocabulary-dream:<project>` conversation (the `memory-dream:<project>` pattern), so run instructions cannot feed back into the evidence |
| A dedicated background loop | `dreaming::run` (`dreaming.rs:78`, a 1-second `tick` loop), spawned on its own task at `main.rs:137`, separate from team dispatch | The same loop claims project subjects too (08 §5), with a separate cap so vocabulary runs never take private dreaming's slots. Runs are dispatched, not awaited, so a slow run can't stall the loop or team dispatch |
| Lesson share deduplicates against the published corpus by normalized wording, and links an existing document instead of duplicating it | `intelligence/memory/lessons.rs::share` (`:106`), publishing through `knowledge_files::apply_system_tx` | The same rule for compile `CreateTerm` (an existing term with the same normalized preferred name means "revise", not "create") |
| Control tables keyed by owner | `memory_evidence`, `memory_dream_runs`, `memory_suppressions` are keyed `(org, owner)` | Superseded by 08 §5: the engine and run table are shared, keyed by an explicit `subject_kind` plus a subject ID. Fact storage and term storage stay separate |
| ADR 0011: "Delivery results and team threads are shared material and are not private evidence" | ADR 0011, "Consequences and limits" | Consistent with the plan: shared material is exactly the ontology's evidence. 08 §4 adds a recorded exception: names, never text, learned from personal conversations, with shared corroboration |

## 6. Where domain language enters prompts today

| Agent | Channels | Domain vocabulary today |
| --- | --- | --- |
| Chief (Discovery) | static instructions; per-turn recall (memory, plus the knowledge half that injects nothing); org skills (`guidance.package`); tools it calls itself; subagents | Only what it happens to search for, or what sits in `features/` and decision bodies |
| Delivery minion | the delegation message built in `S/team_work.rs:750-786`; the read-only tree at `/sandbox/knowledge`; `system_knowledge_files action accepted` | Only through the pinned decisions and lessons text |

The runtime skill `knowledge-maintenance` says: **"Do not create a glossary … without a concrete
need."** A product ontology *is* that concrete need, and this line has to change in the same PR
that introduces terms. `brief-authoring` already says "Use established product and domain names",
but nothing tells it where those names are.

## 7. Invariants the plan keeps (non-negotiable)

1. Files are the only source of truth for meaning. Graphs, indexes and inventories are derived
   and can be rebuilt; Postgres holds heads and receipts only.
2. Agents author only `proposed`. Decided bytes are immutable. Lifecycle changes are human-only,
   apart from the request-scope auto-accept under the member's own `approve`.
3. Imports never carry approval.
4. Required guidance is structural, and is either complete or refused. Anything inferred by a
   model can rank, seed or suggest, but **never silently binds**.
5. Per-file audience filtering applies before any derived view, including any glossary injection.
6. Thread minions are read-only for knowledge and deliver against one pinned revision.
7. Private memory stays private. Team vocabulary is project knowledge, not memory.
8. One Studio migration per PR.
