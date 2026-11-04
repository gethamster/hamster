# 01 — NVIDIA auto-ontology: what it actually is

Upstream: `NVIDIA/auto-ontology` at `cdaf61e1` (3 Nov 2026), Apache-2.0. The repo was read but
nothing in it was run. Paths are relative to the upstream root. Full notes with every citation are in
[research/upstream-core.md](research/upstream-core.md) and
[research/upstream-agent-contract.md](research/upstream-agent-contract.md).

## 1. One paragraph

Auto Ontology is a text-to-SQL product with a **semantic layer** in front of it. It ingests a
warehouse's physical catalog (databases, schemas, tables, columns, FKs, query logs). An LLM pass
then "compiles" a semantic layer of **Terms** (business entities), **ColumnAttributes** (a Term's
fields), **SQL attributes** (named reusable expressions mined from query logs) and **semantic FKs**
(relationships between attributes). Agents read that layer through a deliberately small read-only
MCP surface and three skills (setup, management, query). At question time the layer is used to pick
candidate tables and columns, render authoritative join paths into the prompt, and validate the
generated SQL against the relationship graph and live data.

## 2. Architecture, reduced to what matters for us

```
 physical inventory (source-owned, re-scannable)        semantic layer (curated + compiled)
 ───────────────────────────────────────────────        ───────────────────────────────────
 catalog_database ─┐                                    term ──(synonyms, *_certified, owner)
   catalog_schema ─┤ parent FK + ON DELETE CASCADE       ▲ REPRESENTS         ▲ PROPERTY_OF
     catalog_table ┤                                     │                    │
       catalog_column ── column__has_attribute ──► column_attribute ◄── column__semantic_fk
       column__foreign_key (declared, last_seen sweep)                     (inferred relationship)
       column__join / column__union  ◄── observed in query logs
 sql_query (deduped, counted) ── sql_attribute__sql ──► sql_attribute (named derivation)
                                                        custom_analysis (human "known good" SQL)
 governance: zone (visibility), tag/rule (classification), owner_id (row stewardship)
```

The **two tiers** are the core idea. The physical tier is owned by the source and can be rebuilt
by scanning again. The semantic tier is meaning, and it links *to* the physical tier through
typed edges. Re-ingesting never touches curated meaning: descriptions are coalesced and never
assigned, and a diff refreshes only fields the source owns (`catalog/diff.py:128-156`). Compiling
never touches a table that already has a Term (`dal/datasources.py:852-882`).

## 3. Pipeline stages

| Stage | Deterministic | LLM | Notable rule |
| --- | --- | --- | --- |
| Catalog extract and diff | yes | — | Fails closed when a connector lists something it can't describe (`catalog/extract.py:25-78`) |
| Profiling | yes (`LIMIT 1000`, distinct probe for low-cardinality enums) | — | A circuit breaker counts infra failures, not permission errors |
| FK and grain detection | post-filter, plus a uniqueness veto | one call | "Be conservative. Multiple FKs alone do not make a junction table" |
| Attribute descriptions | source descriptions kept verbatim | blanks only, in batches of 15 | "ONE concise sentence … no speculation" |
| Term proposal | name sanitizer and fallbacks | one call | One Term per table; IS_A, PART_OF and ROLE are forbidden |
| Synonyms | — | an extraction-only call | "Return each alternate name verbatim … do NOT infer" |
| Relationship inference | declared FK → vector search → **LLM picks from the supplied IDs, or abstains** → **live data-containment probe** → **prune on zero overlap** | yes | The LLM can only choose IDs it was given, and the data can veto it |
| SQL-attribute mining | sqlglot extraction, structural dedup | a judge prompt | Literal thresholds are business concepts; `id IS NULL` is plumbing |
| Commit | `_OrderedCommitQueue`: parallel LLM work, commits in canonical order | — | Name ownership stays reproducible across runs |

## 4. Agent contract (the part that is genuinely good)

- **Three skills, each with a typed `assets/runtime-contract.yaml`.** Workflows are written as
  artifact → artifact steps, with required fields, a fixed status list (`receipt_only`, `blocked`,
  `quarantined`, `rolled_back`, …), gates, and a `fail_closed_when` list. `unresolved_gaps` is a
  *required* field of a model spec.
- **Report a gap or a receipt; never invent an operation.** If the installed API cannot express
  a design, the agent returns a model gap instead of weakening the design.
- **The MCP surface is read-only and allow-listed.** It has nine tools out of 87 operations, and a
  catch-all rule excludes everything else. Startup fails if a curated route disappears. Tool
  descriptions are written as prompts, and the handshake instructions teach the call order
  (`search_terms → check_answerable → ask_question`). It is meaning-first: no raw schema browser.
- **Readiness** distinguishes "not set up" from "question not understood", and reports a 403 as
  `unverified` rather than as a blocker.
- **The question contract.** Before writing SQL, restate population, measure and unit, grain,
  grouping, time, and lineage. Then validate in four separate layers: the question, the SQL, the
  rows, and the prose. Keep evidence states distinct: observed, computed, modelled, predicted,
  recommended, committed.
- **Trap evals.** Each eval baits exactly one wrong move with concrete numbers (summing a per-run
  figure across 19 joined rows: 7738.2 vs 147025.8 MWh). Assertions are positive, negative and
  procedural, and are compared against a no-skill baseline.
- **The server holds no credential.** Every call runs as the caller.

## 5. Claimed vs real

| README claim | What the code does |
| --- | --- |
| "Reconcile inconsistent definitions across systems" | Nothing is reconciled. When two Terms collide on a name, one is renamed `Order (db.schema.orders)`. Cross-database relationships are refused. "Reconciliation" at question time means picking one database by entity coverage. |
| "Validate against certified definitions" | Certification is per-field booleans. **Nothing reads them at question time.** Edits keep certification (`sql_attributes/service.py:333-413`). Anyone who can edit can also certify. There is no review queue and no history. |
| "Provenance with every answer" | An answer returns prose, SQL, rows and a step trace. It carries no term or attribute IDs, no certification state and no ontology revision (`mcp/.../chat.py:46-64`). |
| "Fold certified corrections and usage back" | Usage logging exists. The usage score is hardcoded to `0.0` because of a counter-naming bug. The "similar questions" slot is hardcoded to `[]`. Clarification answers and SQL corrections live only for the session. There is no correction-capture endpoint. |
| Ontology | A flat glossary that mirrors the physical model: one Term per table, no hierarchy. There is no versioning, history or supersession. |

The upstream skill says so itself: "Current Auto Ontology certification fields are not an atomic
review/promotion system" (`skills/nvidia-ontology-management/references/publication.md:98-100`).

## 6. Why it still matters to us

The *product* doesn't fit us: we don't do text-to-SQL. Five ideas do transfer:

1. a source-owned **inventory** tier under a curated **meaning** tier;
2. an **evidence cascade** for inferred structure: declared → retrieved → LLM picks or abstains →
   probe → prune;
3. **extraction-only vocabulary**, where aliases must appear verbatim in a cited source;
4. a deterministic **answerability / coverage** pre-flight with an `uncovered` list;
5. the **agent contract** discipline: a read-only surface, typed receipts, gap-not-invention, and
   trap evals.

The gaps are equally instructive. Every weakness in §5 is something our OKF lifecycle already
handles better: accepted-only binding, immutable decided bytes, supersession, revision pins and
human acceptance. So the plan is **not** to port auto-ontology. It is to put its inventory and
compilation ideas *underneath* the governance we already have. See
[02-lessons-and-transport.md](02-lessons-and-transport.md).
