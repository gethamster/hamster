# 02 — Lessons, and how each idea transports to Supabuild

Each upstream pattern below gets one of three verdicts:

- **Adopt**: take it as it is.
- **Adapt**: the idea carries over, but the mechanics change.
- **Reject**: don't copy it.

Every verdict names where the pattern lands in our system. "Data" (warehouse) concepts are
translated into "product" (software delivery) concepts.

## 1. Concept transport table

| auto-ontology | What it is there | Supabuild equivalent | Verdict |
| --- | --- | --- | --- |
| Physical catalog (db → schema → table → column) | Owned by the source, re-scannable, cascading | **Product inventory**: repos, packages and crates, modules, public symbols, HTTP routes, DB tables and columns (from migrations), events and topics, feature flags, env and config keys, CLI commands, UI routes and pages. Derived per `(repo, commit)` | Adapt |
| `Term` | A business entity | **`type: term`** OKF file: the preferred name, verbatim aliases, avoided names, definition, identity, states | Adapt |
| `synonyms` (extraction-only) | Alternate names quoted from text | `term.aliases`, each **verifiably present** in a cited source | Adopt |
| Acronym glossary (a separate Prisma table) | Prompt injection with no link to Terms | No separate store: acronyms are aliases on terms | Reject (the separation) |
| `REPRESENTS`, `HAS_ATTRIBUTE` | A Term is backed by tables and columns | `term.represents`: **anchors** into the inventory (`code:`, `route:`, `table:`, `flag:`, `ui:`) | Adapt |
| `ColumnAttribute` | A field of a Term | `term.states` / `term.fields` inline in the term file (not separate files, because of the file limit) | Adapt |
| `SEMANTIC_FK` and its multiplicity | Relationship between attributes | Term-to-term links: `is_a`, `part_of`, `has` (+`cardinality`), `related_to`, `same_as`, `replaces` | Adapt. AO has no hierarchy; product language needs `is_a` and `part_of` |
| `SqlAttribute` mined from logs | A named reusable derivation | Two existing kinds: **decisions** that `constrains` a term (domain rules), and **goals `Measure`** (metrics). No new "rule" kind | Adapt (smallest change) |
| `CustomAnalysis` (known-good SQL used as a few-shot) | Reuse of trusted prior work | **Exemplars**: accepted `Result` files linked from a term (`rel: exemplified_by`), shown to the minion as "prior work in this area" | Adapt |
| Certification booleans | A decorative badge | Already better: `accepted` status, immutable bytes, supersession, revision pins | Reject (ours wins) |
| Zones | All-or-nothing visibility | Per-file `resources` policy plus `filter_snapshot` (existing) | Already have |
| Owners (row stewardship) | An account or group per row | Optional `supabuild.owner` hint on a term, used for routing review. Not an authority | Adapt (later) |
| Tags and rules (saved searches that re-apply) | Classification | Out of scope for v1 | Reject for now |
| Model interchange YAML | Portable, ID-stable import/export | **The OKF bundle is already our interchange.** Add an "ontology as code" import from a customer repo path, with approval stripped (as imports already do) | Adapt |
| `check_answerable` coverage score | Covered entities / n, plus `uncovered` | **Vocabulary coverage** in `knowledge.context`: Chief supplies the terms it extracted, the server resolves them deterministically, and returns `matched`, `ambiguous` and `uncovered` | Adopt |
| Clarification prompt ("ask about meaning, never which column") | One question at a time | Chief rule: ask about the *business meaning* of uncovered or ambiguous terms, **never about implementation** | Adopt |
| Join-path validation (generated SQL vs the graph, plus a probe) | Checks the output against the ontology | **Terminology check** on delivery output: new identifiers, UI copy and docs in the diff are compared against `avoid` and preferred terms. Deterministic, reported as validation evidence | Adapt |
| Literal near-miss correction | Fix only near misses; leave unknowns alone | The same policy for term checks: flag only near-misses of a known term or a known avoided name. Never flag new words | Adopt |
| Evidence cascade for FKs | declared → vector → LLM pick or abstain → probe → prune | The anchor cascade for terms: declared (doc comment or doc) → retrieval → LLM picks from **supplied candidate anchor IDs** or abstains → **probe: the anchor resolves in the inventory at this commit** → prune anchors that dangle | Adopt |
| Never overwrite curated text; refresh only source-owned facts | Human edits survive automation | Each field is either **source-owned** (anchors resolve or not, inventory facts) or **curator-owned** (definition, aliases, avoid). The compiler only *proposes* changes to curator fields, as superseding proposals | Adopt, made explicit |
| `description_suggestion` kept separate from `description` | Suggestions don't become values | We already have this: proposed vs accepted files | Already have |
| `pii_processed`: user overrides stay put | A removed auto-tag is never re-added | **Rejected proposals suppress re-proposal.** The compiler must not re-propose wording that a human rejected (the same mechanism as ADR 0011 suppressions) | Adopt |
| `_OrderedCommitQueue` | Parallel LLM work, deterministic commits | One verified batch per run, one CAS publish | Already have (dreaming shape) |
| Usage counts (broken: score always `0.0`) | Ranking by use | Term mention counts across accepted scopes, results and threads, used **for ranking only**. Ship with a test that the score actually varies | Adapt, and test it |
| LLM filters that fail open | Keep everything on error | Fail open for *supporting* context only, logged as `degraded`. Never fail open for binding | Adapt |
| Read-only, allow-listed MCP; writes via REST | A small safe tool set | Already true (`knowledge_*` read tools; writes through Chief and human acceptance). New `ontology_*` read tools follow the same pattern | Adopt |
| `runtime-contract.yaml` (typed receipts, fail-closed list) | Honest failure as data | Typed Rust receipts for compile runs and term checks, plus a status enum without a vague "success" variant | Adopt |
| Trap evals | One bait per case, with a baseline | Evals for the new runtime skill and for selection behaviour (see [07](07-plan-of-attack.md)) | Adopt |
| One Term per table; table-private Terms; collisions renamed with a suffix | A flat glossary that mirrors storage | **Reject.** Product concepts span many artifacts. A collision is **data** (`ambiguous`), not a rename | Reject |
| Denormalised `term_name`, `table_id` that isn't an FK | Sync burden on rename | Links by stable file ID only | Reject |
| `replace=true` import default; one-call destructive reset | Destructive defaults | Imports only ever produce proposals | Reject |
| `.semantic_summaries/<db>.json` side channel | Ungoverned domain summary | Everything goes through OKF files | Reject |
| One shared vector store filtered by metadata | Cross-tenant leaks have happened | No embeddings in v1. If we add them later, index per `(project, revision)`, as `graph::cached` does | Reject for v1 |

## 2. The ten lessons that shape the design

1. **Meaning is curated, inventory is scanned, and they meet at typed anchors.** Keep them
   separate. Inventory is a derived artifact per commit and never authoritative knowledge.
   Meaning lives in OKF.
2. **Certification is worthless unless retrieval uses it.** Ours already does: only `accepted`
   binds. Keep it that way for terms. A proposed term is shown as a *proposal*, never as the
   vocabulary to use.
3. **Edits must reset trust.** Ours already does: decided bytes are immutable, so any change is a
   superseding proposal. The compiler inherits this.
4. **The LLM chooses only from what it was handed, may abstain, and data can veto it.** Every
   machine-inferred anchor or alias must be checked deterministically against the inventory or
   the cited evidence before it can even be *proposed*. This is the dreaming verifier pattern.
5. **Aliases are extracted, not invented.** An alias must appear verbatim in a cited, readable
   source. Paraphrase is new learning and needs its own evidence.
6. **An ambiguity is a record, not a rename.** Two non-historical terms that share an alias must
   declare it (`rel: ambiguous_with`). Otherwise publication refuses. At request time, ambiguous
   matches go to Chief as questions.
7. **Coverage is a cheap, deterministic pre-flight.** "Do we know these words?" should be answered
   before delegating, with an explicit `uncovered` list, so Chief asks about meaning instead of
   guessing.
8. **Learning without capture is marketing.** Upstream's "learn" is an empty slot. Ours must have a
   named capture artifact (evidence item → proposal), a verifier, a human gate, suppression of
   re-proposals, and a status surface that shows the loop is moving.
9. **Honest receipts.** Compile runs, term checks and coverage results return typed outcomes
   (`applied`, `no_change`, `rejected`, `stale`, `blocked`, `degraded`), never "success" by default.
10. **Test the signal you rank by.** Upstream's usage score was silently `0.0` for its whole life.
    Any ranking signal ships with a test that it changes the order.

## 3. What we deliberately do not take

- Text-to-SQL, profiling, warehouse connectors, KumoRFM, the Next.js gateway and Better Auth. They
  are irrelevant to software delivery.
- Per-field certification. Our granularity is per file.
- A second store for "glossary" or "prompts".
- MCP write tools.
- Upstream's claims that it reconciles definitions, certifies them, or learns from use. We build
  only what we can verify.
