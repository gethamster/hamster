# 04 — Target design: a product ontology that agents speak

> **Settled after this draft:** vocabulary is learned and applied **automatically**, including from personal Chief conversations, and dreaming reviews past terms. Where this page describes a person accepting or rejecting terms, [08-automatic-vocabulary.md](08-automatic-vocabulary.md) overrides it.

## 1. Goal and non-goals

**Goal.** Every agent in a project uses the customer's *own* names for their product. Concretely:

- Chief, when it talks with people.
- product-author, when it writes product write-ups and scopes.
- The delivery minion, in code identifiers, UI copy, docs and commit messages.

Each name is tied to where it lives in the product (code, routes, tables, flags, screens) and to
the rules that constrain it. The vocabulary improves from evidence and corrections without ever
gaining authority on its own.

**Non-goals for v1:**

- embeddings;
- cross-project ontology sharing (§7 discusses it);
- a graph visualization;
- automatic acceptance of anything;
- blocking delivery on terminology.

## 2. Model

### 2.1 Two tiers

```
            MEANING (curated, OKF, human-accepted)                 INVENTORY (scanned, derived, per commit)
 ┌──────────────────────────────────────────────────────┐   ┌────────────────────────────────────────────┐
 │ vocabulary/release-cohort.md   type: term            │   │ inventory @ (project, repo, commit)         │
 │   preferred, aliases, avoid, definition, states      │   │   code:packages/sandbox-access/src/…#Cohort │
 │   represents: [anchors] ─────────────────────────────┼──►│   route:POST /api/v1/releases/cohorts       │
 │   links: part_of → vocabulary/release.md             │   │   table:release_cohorts                     │
 │          constrained_by → decisions/one-active.md ◄──┼─┐ │   flag:release_cohorts_v2                   │
 └──────────────────────────────────────────────────────┘ │ │   ui:/releases/cohorts "Release cohorts"    │
 decisions/one-active-promotion.md  type: decision       ─┘ └────────────────────────────────────────────┘
 goals/…  type: Measure          results/… type: Result (exemplars)
```

**Meaning** is OKF files, governed exactly like today's files.

**Inventory** is a **derived, rebuildable JSON artifact** per `(project, repo, commit)`:

- It is stored as a digest-verified object, with a receipt row pointing at it.
- It is never authoritative for meaning; it is a cache of what the code says.
- It sits in the same position as `graph::cached`, except it persists, because scanning costs more
  than rebuilding the graph.

### 2.2 The `term` kind

Folder: `vocabulary/`. One term per file, so each term has its own lifecycle (see §6 for the
scale cost).

```yaml
---
id: 3f2c0e9a-…                      # stable; survives rename
type: term
title: Release cohort
supabuild:
  status: proposed                  # agents and the compiler author proposed only
  applies_to: [releases]            # the scope keys this term stands for (see §4.3)
  rationale: Introduced by the cohort enrollment work; used in Studio UI and the CLI.
  source:                           # evidence refs; required for term files
    - inventory:oss-system@ccadfe9d
    - thread:5b1e…#event-42
  capture_id: corr-5b1e-42          # only when this proposal comes from a correction
  term:
    preferred: Release cohort       # the name agents must use
    aliases: [cohort]               # each must appear verbatim in a cited source
    avoid:                          # names agents must not use for this concept
      - name: tenant group
        reason: Retired name (renamed in #490); still in old migrations.
    definition: >-                  # business identity and population, one or two sentences
      A named set of installations that receive the same release track together.
    identity: Unique by (installation catalog, cohort name).
    states: [draft, enrolled, promoted, retired]
    represents:                     # inventory anchors; resolved per commit
      - table:release_cohorts
      - route:POST /api/v1/releases/cohorts
      - code:packages/system/src/releases/cohort.rs#Cohort
  links:
    - {rel: part_of, target: vocabulary/release.md}
    - {rel: has, target: vocabulary/enrollment.md, cardinality: many}
    - {rel: constrained_by, target: decisions/one-active-promotion.md}
    - {rel: exemplified_by, target: results/7a1…/result.md}
---
# Release cohort

Definition, examples, and **counterexamples** ("not the same as a release track: a track is …").
```

The body follows upstream's modeling rule. Define the concept by **business identity and
population**. Similar names, or the same current rows, do not make two concepts the same.

**Ownership of each field (source-owned vs curator-owned):**

| Field | Owner | Who may change it |
| --- | --- | --- |
| `preferred`, `aliases`, `avoid`, `definition`, `identity`, `states`, `links` | curator | A proposal that supersedes the term, from Chief, the compiler, or a human edit. Accepted only by a human |
| Whether each `represents` anchor resolves at a commit | source | Recomputed from the inventory and never written into the file. Shown as `resolved` or `dangling` |
| `represents` list membership | curator | A proposal. The compiler may *propose* additions, which must resolve in the inventory, and removals of anchors that have dangled for N scans |

### 2.3 Relations

| rel | Meaning | Binds? |
| --- | --- | --- |
| `is_a` | taxonomy (a "Promotion" is a "Release action") | no (context) |
| `part_of` | composition | no in v1. Constraint inheritance is decision D4 in the README |
| `has` (+ `cardinality: one\|many`) | association | no |
| `related_to` | weak association | no |
| `same_as` | the same concept in another product or area, for reconciliation | no |
| `replaces` | this term renames an older one; the old term should be `avoid`ed | no |
| `ambiguous_with` | a declared alias collision between two terms | no (forces a question, §4.4) |
| `exemplified_by` | an accepted Result that shows prior work in this area | no |
| `constrained_by` / `depends_on` / `constrains` | **existing binding semantics, unchanged** | **yes** |

Domain rules stay **decisions**: "a cohort has at most one active promotion" is a decision that
`constrains` the term. Metrics stay goals `Measure`. That keeps our existing guidance semantics
intact and adds only one kind.

`Link` gains an optional `cardinality`. Today the parser ignores unknown keys inside a link
mapping, so older readers stay compatible [V: `okf.rs:136-150` reads only `rel` and `target`].

### 2.4 Inventory anchors

An anchor is `kind:locator`. The resolution rules are deterministic:

| kind | Locator | Scanned from (v1) |
| --- | --- | --- |
| `code` | `path` or `path#Symbol` | file tree; `pub` item names in Rust and TS exports (regex level in v1; tree-sitter later) |
| `pkg` | package or crate name | `Cargo.toml`, `package.json` |
| `route` | `METHOD /path` | OpenAPI files; axum `.route("…")` and Next.js `app/**/route.ts` patterns |
| `table` | `table` or `table.column` | SQL migrations (`CREATE TABLE`, `ALTER TABLE … ADD COLUMN`) |
| `flag` | flag key | a configurable list of flag-definition patterns |
| `env` | variable name | `.env.example`, `env::var("…")` |
| `cli` | `cmd sub` | clap derive, `help.txt` |
| `ui` | route path, or a quoted visible label | Next and React route files; i18n catalogs |
| `doc` | path`#heading` | Markdown docs |

The inventory also records **identifier tokens**: split names (`ReleaseCohort` →
`release cohort`) with frequency. The coverage check (§4.4) and the compiler use these as
"the product's own words".

## 3. Where meaning comes from

The learning engine in [05](05-learning-engine.md) builds and maintains terms. In short there are
three sources:

1. **Bootstrap**: an inventory scan plus existing OKF documents (features, decisions, scopes,
   documents) plus configured research sources (customer docs, OpenAPI). A compile run proposes a
   first vocabulary as a batch.
2. **Corrections**: a person says "we call it X, not Y" in a thread, or edits a document. Chief
   proposes a superseding term, using `capture_id`, exactly as lessons work.
3. **Drift**: each new inventory scan shows anchors that dangle and identifiers that are new and
   frequent. The compiler proposes changes, which are suppressed if a human already rejected them.

## 4. Retrieval and selection changes

All of these are deterministic. None of them uses a model on the server.

### 4.1 Alias index (graph.rs)

When `Graph::build` builds a revision, it adds a **term index**: normalized preferred names and
aliases → term IDs, plus avoided names → term IDs. It only includes `accepted` terms, plus
`proposed` terms flagged as proposals. The index is cached with the graph, so it inherits the
audience filtering in `graph_at`. Preferred names and aliases are weighted ×3 in BM25, the same as
`applies_to`.

### 4.2 Terms as seeds

In `context::prepare`, a request that mentions an accepted term's preferred name or alias makes
that term a **seed**. The match is a whole-phrase match on the token sequence, which is stricter
than BM25. Its binding links (`constrained_by` …) then pull in the required decisions through the
**unchanged** closure in `selection::select`. This is how speaking their language turns into
following their rules.

This is the same mechanism that makes a `features/` document a seed today, only more precise. It
changes delivery behaviour **only** for projects that have accepted terms carrying binding links.

### 4.3 Expanding scope keys through aliases

Today `applies_to: checkout` matches a request only if the request contains "checkout"
(`key_match`). With terms, if an accepted term has `applies_to: [checkout]` and the aliases
`basket` and `cart`, then a request that says "basket" also matches **checkout**-scoped lessons
and methods. The reason is recorded as `{"kind":"appliesTo","key":"checkout","matched":"alias","term":<id>}`.

`acceptance::current` filters by exact equality (`acceptance.rs:244-247`). It should switch to
the same normalized matching so the two paths agree. That is a small, separate fix.

### 4.4 Vocabulary coverage (the answerability pre-flight)

`knowledge.context` accepts an optional `terms: [string]`: the noun phrases Chief extracted from
the request, which is the LLM part done on the agent side. The server resolves each one
deterministically:

```json
"vocabulary": {
  "matched":   [{"phrase":"cohort","term":"<id>","preferred":"Release cohort","via":"alias"}],
  "avoided":   [{"phrase":"tenant group","term":"<id>","preferred":"Release cohort","reason":"…"}],
  "ambiguous": [{"phrase":"track","terms":["<id>","<id>"]}],
  "proposed":  [{"phrase":"enrollment","term":"<id>","status":"proposed"}],
  "uncovered": ["promotion window"],
  "coverage": 0.6
}
```

Rules:

- The vocabulary section is **supporting**. It never adds a `Gap` and never blocks `bind`.
- Chief's skill says: before delegating, ask about the business meaning of `ambiguous` and of
  material `uncovered` phrases. Ask one question at a time, and never ask about implementation.
  This is upstream's clarification rule.
- `avoided` hits are surfaced so Chief replies in the preferred term and says so once ("we call
  that a *release cohort*").

### 4.5 A vocabulary bucket in `Selection`

`Selection` gains `vocabulary: Vec<(Uuid, Vec<Value>)>`. It holds accepted terms that are seeds,
are linked from seeds, or match `terms`. It is capped at 32. Past the cap it reports
`vocabularyTruncated: n` rather than a gap, because vocabulary is supporting context. It is
pinned in `bind()` with `fileId` and `contentSha256`, the same way decisions are, so delivery uses
the exact accepted bytes.

## 5. Prompt surfaces: how agents end up speaking it

### 5.1 Chief (Discovery)

- **Per-turn vocabulary recall.** This is a new `vocabulary.glossary {text}` capability: alias match
  over the turn text, returning at most about 2,000 characters of `preferred — definition (avoid:
  …)` lines, audience-filtered through `graph_at`.
  - It **replaces** the knowledge half of `A/src/memory.rs::recall`. On both main and the memory
    branch, that half reads a response shape that no longer exists and so injects nothing.
  - It is project knowledge, so it is allowed in project Discovery conversations, where private
    memory is not (ADR 0011).
- `system_knowledge_context` returns `vocabulary` (§4.4).
- New read tools are `vocabulary_terms` (list or search terms), `vocabulary_term` (one term, with
  anchor resolution at a commit) and `vocabulary_coverage` (§4.4 on demand). They follow the
  `goals.rs` adapter pattern and are read-only.

### 5.2 product-author, knowledge-curator and the new skill

- A new runtime skill, **`product-vocabulary`** (`A/agent/skills/product-vocabulary/SKILL.md`),
  covers:
  - how to read and use terms;
  - how to propose a term or a correction (with `capture_id` and `source`);
  - the extraction-only alias rule;
  - ambiguity declaration;
  - asking about meaning, not implementation;
  - preferring the smallest change (add an alias rather than a new term).
- `knowledge-maintenance`: replace "Do not create a glossary" with "Keep the project vocabulary in
  `vocabulary/` terms; do not create a second glossary".
- `brief-authoring`: "Use established product and domain names" becomes "Use the preferred term
  for every matched concept; never use an `avoid` name".
- The curator subagent loads `product-vocabulary` and `knowledge-authoring`. It doesn't load
  `knowledge-authoring` today.

### 5.3 Delivery minion

The delegation message (`S/team_work.rs:771-786`) gains one block:

```
Vocabulary (use these names in code identifiers, UI copy, docs and commits; never the avoided names):
- Release cohort (vocabulary/release-cohort.md, file …): avoid "tenant group". Lives in table:release_cohorts, route:POST /api/v1/releases/cohorts.
```

The minion's instructions also say:

- New identifiers should follow the term's existing anchors, for example `Cohort` in `cohort.rs`.
- If it must name a concept that isn't in the vocabulary, it records that in its result as
  `new_terms`. That record is evidence for the compiler, and the minion does not author knowledge
  itself (invariant 6).

### 5.4 Terminology check (output validation)

`terminology.check` is a deterministic check over a code checkpoint diff:

- It tokenizes **added** identifiers, string literals in UI files, and Markdown.
- It flags whole-phrase hits of `avoid` names and near misses of preferred names, such as
  `ReleaseCohrot` or `release_cohort` against an existing `cohort` anchor style. It follows the
  literal-check rule: flag only near misses of *known* words and never flag new words.
- It runs as a validation step and records `terminology: {avoided_hits[], near_misses[],
  new_terms[]}` in the Result.
- It is **non-blocking in v1** and reported to the reviewer. Decision D5 is whether it ever blocks.

## 6. Scale: the 128-file / 1 MiB limit

A mid-sized product has 100–400 terms, at roughly 1.5–3 KB each. On top of the existing decisions,
scopes and results, that breaks both limits (`mod.rs:75-79`, mirrored in the agent's
`merge_files`). The options:

| Option | Pros | Cons |
| --- | --- | --- |
| **A. Raise the limits** (for example 2,048 files and 16 MiB), and make the agent checkpoint send **changed files plus the base revision** instead of the whole tree; the server reuses the unchanged object refs, as `apply_system_tx` already does | Keeps one bundle and one revision, so every invariant holds. The manifest already references object versions, so unchanged files cost nothing | The graph build and the `/sandbox/knowledge` copy (32 MiB cap) grow, and MAP.md grows. All of these need measuring |
| B. Dense area files (`vocabulary/billing.md` with many terms) | Fits today's limits | One acceptance covers a whole area. That is per-field certification again, the upstream mistake |
| C. A separate ontology bundle with its own head per project | Independent limits | Two revisions to pin, cross-bundle links, a second publication path. Too much new machinery |

**Recommendation: A**, landed as its own PR before terms ship. MAP.md should list terms in a
compact `vocabulary` section (preferred | aliases | status), not one wide row each.

## 7. Projects, organizations, and "users' products"

- v1 is **per project**, because knowledge is per project today. Most customers start with one
  product.
- An organization with several products shares words ("workspace", "seat"). v2 options:
  - (a) an org "vocabulary library" project, with terms copied in as proposals using `same_as`
    links back;
  - (b) real cross-project links, which would need cross-project read authorization in selection.
  - (a) needs no new authority model. Decision D6.
- **A person's own phrasing** ("I say 'env' for environment") is private memory under ADR 0011,
  not team vocabulary. The bridge is the existing lesson offer: extend dreaming offers with a
  `term` kind. The owner shares it, and it lands as a *proposed* term. A private fact never becomes
  team vocabulary without its owner sharing it and a team member accepting it.

## 8. Studio UI

- Knowledge library: a **Vocabulary** filter (`type: term`) showing preferred name, aliases,
  avoid, status and anchor health (resolved or dangling at the latest scan).
- Term document view: the existing Links, Review and Activity panels, plus an **Anchors** panel.
- **Compile review**: a compile run's proposals arrive as one thread artifact set, grouped as new
  terms, alias additions, avoids, anchor changes and supersessions. Each file is accepted or
  rejected separately with the existing `decide_tx` (no batch accept, so each decision stays
  bound to one revision). Rejections feed suppression (05 §4).
