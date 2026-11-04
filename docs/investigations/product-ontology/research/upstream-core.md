<!-- Raw research notes, 2026-11-04. Upstream NVIDIA/auto-ontology @ cdaf61e1 (paths relative to that repo); oss-system @ ccadfe9d. Read-only; nothing upstream was executed. -->

# NVIDIA auto-ontology: how the ontology is built, stored, reconciled, governed and learned

Source: read-only clone at `scratchpad/upstream/auto-ontology` (nothing executed). All citations are
`path:line` relative to that repo root. "AO" means auto-ontology.

**Summary.** The marketing claims (README:9-16: "reconcile inconsistent definitions across systems",
"validate against certified definitions", "fold certified corrections and usage back") are much
larger than what the code does. The real core is smaller and more useful to us:

- a **two-tier graph in Postgres**: a physical catalog, plus a semantic layer of Terms, attributes and
  relationships;
- a **per-table LLM compiler** that only ever adds, and refuses to overwrite curated text;
- **evidence-gated relationship inference**: declared, then vector search plus an LLM pick, then a
  live-data probe, then pruning;
- **mining reusable "SqlAttributes" from query logs**;
- an **id-stable YAML interchange format**;
- **retrieval and validation at question time** that check generated SQL against the relationship
  graph and live data.

Certification is a UI flag that nothing downstream reads. The "learning loop" is mostly humans
curating plus re-ingesting query logs, and the usage ranking inside it is deliberately switched off.

---

## 1. Data model

The single source of truth is `auto_ontology/dal/schema.py` (SQLAlchemy Core, no ORM). Alembic is
squashed to one baseline (`alembic/versions/c778a7d94c20_create_the_auto_ontology_schema.py:5-11`)
plus 6 small follow-ups (owner_id, user groups, pii_processed, semantic-FK join default, trigram
index). The module docstring states four structural rules (`dal/schema.py:11-36`):

1. Containment is a parent FK with `ON DELETE CASCADE`, not an edge table. So deleting a database
   is one statement.
2. Ids are `text` UUIDs. An opaque string survives URLs, vector-store keys and YAML round-trips.
3. Catalog tables use the `catalog_` prefix.
4. **Association tables contain exactly one `__`; entity tables contain none** (`column__has_attribute`
   vs `column_attribute`). Table names are self-describing.

### 1.1 Catalog tier (physical)
- `catalog_database` (name unique, connection JSONB if no Vault, dialect, description +
  `description_certified`, `owner_id`, `pulled` timestamp): `dal/schema.py:179-199`.
- `catalog_schema`, `catalog_table` (`pk text[]`, `table_type`, `is_junction_table`),
  `catalog_column` (`data_type`, `sample_values` JSON-as-text, `format`, `is_unique`,
  `is_nullable`, `ordinal_position`, `pii_processed`): `:201-297`.
  - `is_junction_table` is **monotonic**: "Compilation deliberately never clears the flag: a later
    uncertain LLM response must not erase prior evidence" (`:244-247`).
  - `format` stores how values are *written* (`YYMMDD`). It exists because "a wrong guess yields SQL
    that runs, returns nothing, and looks right" (`:270-279`).
- Edges:
  - `column__foreign_key` (declared FKs) has a `last_seen` stamp. Each ingest deletes the keys it did
    not see (`:299-320`, `catalog/write.py:146-155`).
  - `column__join` / `column__union` hold *observed* joins and unions from query logs. A `refs text[]`
    accumulates `"<sql_id>|<condition>"` (`:323-355`).
  - `table__join` is written only by model import (`:358-375`).
- Usage tier:
  - `sql_query` stores the full text with md5-unique index, `query_count`, `total_counter`,
    `last_seen`, `last_query_timestamp`, and a structural fingerprint (`nodes_count`, `join_count`,
    `union_count`) for dedup (`:381-409`).
  - `sql_query__table` and `sql_query__column` record which tables and leaf columns a statement
    touches (`:413-450`).

### 1.2 Semantic tier (the ontology)
- **`term`**: `name`, `description`, `source` (default `'semantic'`), `synonyms text[]`,
  **`name_certified`**, **`description_certified`**, `owner_id`, `created/modified/created_by/modified_by`,
  `imported_id`; `UNIQUE(name, source)` (`:456-470`).
  - `modified`/`modified_by` are written **only by a human save**. "Compilation rewrites descriptions
    on its own and does not count", and a null author reads as "Auto Generated" (`:131-153`). This
    separates provenance (human vs machine) without a separate audit table.
- `table__term` (REPRESENTS, Table→Term, many-to-many): `:473-485`.
- **`column_attribute`**: `name` (display label), `description`, `datatype`, `source`,
  `source_column`, `term_name` (a denormalised copy), `table_id` (deliberately not an FK),
  `certified`, `description_suggestion`, `pii_processed`. The 5-part merge key is
  `UNIQUE(name, source_column, term_name, table_id, source)` (`:487-522`).
- `column_attribute__term` (PROPERTY_OF) with `UNIQUE(attribute_id)`, so there is **one Term per
  attribute** (`:524-545`).
- Two distinct Column→ColumnAttribute edges, kept as separate tables on purpose (`:547-597`):
  - `column__has_attribute`: "this column *is* an instance of the attribute".
  - `column__semantic_fk`: "this column *references* the attribute", with `use_in_join_paths bool`.
  - Relationships therefore point at **semantic attributes, not physical columns**.
- **`sql_attribute`**: `name` unique, `description`, `expression` (a full SELECT), `source ∈
  {manual, sql, table, bridgeTable}` enforced by CHECK, `certified`, `owner_id`,
  `description_suggestion` (`:599-623`). Edges: `sql_attribute__term` (one Term) and
  `sql_attribute__sql` (HAS_SQL→`sql_query`) (`:625-663`).
- **`custom_analysis`**: user-authored named SQL, linked to `sql_query` (`:665-690`).
  `pql_analysis` is the predictive twin; `text_attribute` and `analysis` exist as placeholders that
  nothing writes (`:692-723`).
- Labels and relations live in `semantic/constants.py:17-36`:
  - labels: Term, ColumnAttribute, SqlAttribute, TextAttribute, Analysis, PqlAnalysis;
  - relations: HAS_ATTRIBUTE, PART_OF, PROPERTY_OF, IS_A, ROLE, REPRESENTS, SEMANTIC_FK.
  - **IS_A / PART_OF / ROLE are declared but explicitly forbidden** in the term prompt (rule 4,
    `semantic/term_extractor.py:47`). There is no taxonomy or hierarchy.

### 1.3 Governance tier
- **Zones** (access control):
  - `zone` (name, color, `enabled`) and polymorphic `zone_target` with three nullable FKs plus
    `CHECK num_nonnulls(...)=1` (`:729-788`). They chose this over a `(kind,id)` pair so that
    cascades remove grants ("dangling grants … is an access-control bug").
  - Visibility is **all-or-nothing**: a Term represented by any out-of-zone table is hidden entirely
    (`dal/terms.py:16-18`).
- **Tags**:
  - `tag` has a case- and trim-insensitive unique expression index (`:794-858`).
  - `tag_target` is polymorphic over term, table, column, column_attribute and sql_attribute
    (`:870-980`). It records `tagged_by` (a human) **xor** `rule_id` (a rule). `ON DELETE CASCADE`
    on the rule means "a rule-applied tag is the rule still holding, not a fact of its own"
    (`:924-939`).
  - One row per (tag, object), so "whichever came first keeps the row" (`:941-943`).
- **Rules**: `rule` is a *saved global search* (`search_term`, `text_match_option`, `filters` JSONB)
  plus `rule__tag`. It is replayed after every compilation or ingest (`:986-1084`,
  `ingestion_service/rules.py` docstring).
- **Owners**: a single `owner_id` (account *or* group id, not an FK) on database, schema, table,
  term and sql_attribute. Columns and column attributes inherit from their table or term
  (`dal/schema.py:156-172`, `dal/owners.py`).
- **PII override persistence**: `pii_processed` is set once auto-classification has run. "Removing
  an automatically assigned PII tag is a user override and must not make the next ingest add it
  back" (`:291-294`, `:504-510`).
- `semantic_compilation_history` holds run status. `dal/schema_version.py` only checks the Alembic
  revision (`:5-21`). **There is no ontology versioning, history or supersession table.**

### 1.4 Certification
There are per-field booleans: term name, term description, attribute `certified`, table and column
`description_certified`. The Term rollup is a single SQL CASE (`dal/terms.py:156-234`):

```
certified = name_certified + description_certified + Σ attr.certified (column + sql attrs, zone-visible)
total     = 2 + count(attrs)
→ 'certified' if all, 'pending' if none, else 'partial'
```

It is set via PATCH (`server/terms/router.py:226-236`). **Certification is never read by
compilation, retrieval, prompting or validation.** Outside the UI and search badges, `certified`
appears only in `dal/search.py:353-360` and the server routers (grep over `retrieval/`, `semantic/`
and `vdb/`: none). It does not lock edits. A semantic reset deletes certified rows like any other
(`dal/reset.py:66-163`). The project's own skill says so: "Current Auto Ontology certification
fields are not an atomic review/promotion system" (`skills/nvidia-ontology-management/references/publication.md:97-100`).

---

## 2. Semantic compilation pipeline

Entry is `semantic/compile.py:33-127`, a global LLM concurrency bound
(`SEMANTIC_LLM_MAX_INFLIGHT=6`, `:30`) and four stages:

1. `compile_semantic_layer`: per-table Terms and attributes (`semantic/pipeline.py:126-239`).
2. `resolve_semantic_fks`: relationships (`semantic/semantic_fk.py:91-100`).
3. `suggest_sql_attributes`: mined from query history (`semantic/sql_attribute_suggester.py:584`).
4. `build_bridge_tables_sql_attributes`: junction joins (`semantic/bridge_tables.py:216`).

Stages 2-4 are skipped on cancel because "none of them is required for the Terms just written to
be usable" (`compile.py:74-86`). The scheduler runs once at startup and then 24h after the last
run. Its first pass waits for the ingest scheduler, so it cannot compile against an empty catalog
(`ingestion_service/semantic_scheduler.py` docstring).

### 2.1 Work list: incremental only by "table has no Term"
`fetch_all_tables_without_term` (`dal/datasources.py:852-882`) is the entire incremental rule. A
table that already has a Term is never revisited. Tables are processed with 3 workers, but
**commits run in canonical (db, schema, table) casefolded order** via `_OrderedCommitQueue`
(`pipeline.py:30-123`). Expensive LLM work stays parallel, while ownership of colliding Term names
stays deterministic across runs. Cancellation skips turns without blocking (`:49-68`).

### 2.2 Per-table steps (`semantic/visit_enter.py:753-911`)
1. **Live profiling (deterministic, warehouse):** `calculate_columns_profiling`
   (`visit_enter.py:406-750`).
   - Runs `SELECT * LIMIT 1000` and computes, per column, `is_unique` and the top 5 values. For
     low-cardinality text (≤25 distinct) it adds a `SELECT DISTINCT … LIMIT 26` probe so rare enum
     values like 'Banned' are captured (`:67-72`, `:362-403`).
   - Infers the date `format`, warns on mixed date shapes (`:96-102`, `:731-741`), and annotates
     JSONB keys with unit markers (`:80`).
   - A per-warehouse circuit breaker stops sampling after 3 consecutive timeout or infra failures.
     Permission and type errors do not count (`:166-243`).
   - Results are persisted to `catalog_column`.
2. **FK and grain detection (one LLM call):** `suggest_potential_foreign_keys`
   (`semantic/fk_suggester.py:117-233`).
   - Prompt (`:28-74`): return `fk_suggestions` (with rationale), `pk_column_names`, and
     `is_junction_table` + rationale. It is explicit about negatives (measures, names, timestamps,
     "a satellite … with one parent FK", "event or transaction tables whose rows have their own
     business identity") and says "Be conservative. Multiple foreign keys alone do not make a table
     a junction table."
   - Profiling evidence is injected as `[is_unique: false]`. A non-unique column can never be a PK
     (`:70-74`, enforced again in code at `:191-196`).
   - Post-filtering: only allowed candidate names survive, duplicates are dropped, and a
     deterministic rule adds any non-unique UUID column that is not the PK (`:197-227`).
   - A junction flag needs **both** the LLM decision and ≥2 FK roles (`visit_enter.py:825-838`).
3. **Attribute specs (deterministic + LLM):** `column_attribute_specs` (`semantic/deterministic.py:218-278`).
   - FK columns (declared ∪ suggested) are excluded and become relationships, not attributes.
   - **A source-provided description is kept verbatim.** Only blank columns go to the LLM, in
     batches of 15 (`:29`, `:233-237`). The prompt asks for "ONE concise sentence … factual … no
     speculation" (`:32-40`).
   - Samples and the date format are appended to descriptions (`:81-120`).
   - A robust name-matching repair handles the model echoing back `"col (TEXT)"` (`:160-179`).
4. **Term proposal (LLM):** `extract_term` (`semantic/term_extractor.py:220-262`).
   - System prompt (`:33-51`): "Strongly prefer ONE Term per table … second Term ONLY when the table
     is a true junction"; "Never split a single entity into separate Terms for its core fields versus
     its metadata, lifecycle, or audit fields"; user-friendly names with spaces; assign EVERY column
     to exactly one Term with a `display_name`; no IS_A/PART_OF/ROLE; variant tables
     (ARC/HIST/STAGING/TEMP) prefix display names ("Archived …", "Historical …").
   - Inputs: table name, description, ≤40 candidate columns, and an optional `DomainSummary`
     (domains, core entities) loaded from `.semantic_summaries/<db>.json` (`semantic/domain.py:20-36`).
   - Sanitization (`term_extractor.py:134-200`):
     - names must match `^[A-Z][A-Za-z0-9]*( …)*$` or fall back to a name derived from the table;
     - unknown or duplicate columns are dropped;
     - **unassigned columns fold into the first Term**;
     - an empty result falls back to "Business entity represented by table X".
   - **Synonyms come from a second, extraction-only LLM call**: "Return each alternate name
     verbatim … Do NOT infer, guess, or add any name that is not directly written in the
     description" (`:66-78`, `:203-217`). Aliases are only ever *extracted from text*, never
     invented.
5. **Commit (serialized):** `_commit_terms` → `upsert_table_term` (`dal/terms.py:417-516`).
   - The Term is **table-private**. Candidate names are tried in order: `name`, then
     `name (db.schema.table)`, then `name (table_id)`. An existing Term is reused only if it is
     represented by exactly this table. Otherwise the next, more qualified name is tried.
     `ON CONFLICT DO NOTHING` handles races.
   - `merge_column_attribute` (`dal/attributes.py:57-132`) upserts on the 5-part key. It
     **coalesces the description**: "a merge that has nothing to say about the description must
     not erase a curated one". The attribute and its two links are written in one transaction.
6. **Embed:** the Term and its attributes go into the pgvector semantic collection
   (`semantic/embed.py:206-290`). Text format:
   - `"Term: {name}. {desc}"`;
   - `"ColumnAttribute: {attr} of Term {term} ({synonyms}). {desc} samples…"`;
   - metadata includes `label`, `id`, `table_id`, `source_column`, `is_unique`, `database_name`,
     `data_type`.

### 2.3 Relationship inference: `resolve_semantic_fks` (`semantic/semantic_fk.py`)
The work list is every column with neither SEMANTIC_FK nor HAS_ATTRIBUTE (`dal/attributes.py:447-517`).
Resolution is a cascade, cheapest and most certain first (`semantic_fk.py:5-24`, `:158-283`):
1. **Declared FK fast path:** map to the target column's ColumnAttribute. Self-references to the
   same table are rejected.
2. **Vector search:** two queries (full context and name only), top 3 each, excluding the same
   table (`:466-528`).
3. **LLM pick** from the candidate ids (`:67-78`, `:655-710`): "Only pick a candidate when you are
   confident … Do NOT guess. If unsure, return null." The returned id must be in the candidate set
   (`:701-708`).
4. **Live-data fallback when the LLM abstains:** among hits with the same column name, keep those
   whose live column contains *every* FK sample value. This uses a bounded read-only
   `ProbeExecutor` and sqlglot-built SQL, and the closest vector distance wins (`:531-640`).
5. **Prune:** delete any inferred edge whose source shares **no** value with its target, or whose
   source is all NULL (`:103-155`). "No overlap at all is the only test applied … a low share is no
   proof."
6. **Join default:** for each (source table, target attribute) group with several FK columns, an
   LLM picks the one default unqualified join. It has a deterministic fallback and id validation
   (`:286-418`). The result is stored as `use_in_join_paths`.

`merge_semantic_fk` re-checks that both ends are in the same database before writing, rather than
trusting the vector filter (`semantic_fk.py:246-252`).

### 2.4 SqlAttribute mining from query logs (`semantic/sql_attribute_suggester.py`)
For each Term (`:584-763`):
- Fetch the SQL that touches its tables.
- Extract candidate sub-expressions with sqlglot (`:130-227`): WHERE comparisons with a non-column
  operand, aggregates, functions, CASE, HAVING, JOIN ON predicates, and UNION/INTERSECT/EXCEPT
  branches. Bare columns, literals and pure `col = col` FK equalities are excluded.
- Rank, take the top 10, and pass them to an LLM judge.
- Rewrite each kept expression into a valid SELECT, validate it against the catalog, and create it
  with `source='sql'`, linked back to its source `sql_query` rows.
- Duplicates are removed by a run-wide `seen_expressions` set and by name/expression conflict
  exceptions.

The judge prompt (`:496-571`) is the most domain-opinionated prompt in the repo:
- **ALWAYS** promote a column-versus-literal predicate ("Literal values encode business thresholds
  and categories"), **except** surrogate-id literals (`id = 12`).
- **NEVER** promote same-table structural checks (`start_date < end_date`) or `IS NULL` on `*_id`
  columns ("LEFT JOIN absence checks — structural plumbing").
- **ALWAYS** promote frequent JOIN or UNION patterns that encode a named sub-population, e.g. a
  UNION over different join paths to the same entity → "Task Participants".
- Names in Title Case, and the expression copied verbatim.

**Usage ranking is deliberately inert:**
- `_usage_score` returns `0.0` (`:69-118`). The writer stores `count_{month}_{year}` but the reader
  expects `count_monthly_YYYY_MM` (`catalog/query_stats.py` docstring, `catalog/model/query.py:33`).
- The "fix, when made deliberately, is to score by `total_counter`" (`:101-110`).
- So the prompt's `[N uses]` is always `[0 uses]`, and order is insertion order.
- In short, **usage does not currently feed meaning** beyond deciding which SQL is attached to
  which Term.

### 2.5 Bridge tables (`semantic/bridge_tables.py`)
Pure-FK tables get no Term of their own:
- An LLM writes a structural `SELECT … JOIN` using "ONLY the FK pairs listed … no WHERE clause with
  literal business filters" (`:179-209`).
- The resulting SqlAttribute (`source='bridgeTable'`) is attached to the better-matching target
  Term. A cross-encoder reranker scores the candidate Terms against the attribute's description
  (`:100-148`).

### 2.6 Lazy description suggestions
`server/sql_attributes/description_suggester.py:24-115` makes an on-demand LLM draft that is
**cached in `description_suggestion`, separate from `description`**:
- it never overwrites the description;
- it is cleared when the name or expression changes (`server/sql_attributes/service.py:367-369`,
  `:437-444`) or the Term is renamed (`server/terms/router.py:246-247`).

---

## 3. Catalog ingestion, diffing, usage

- **Extract:** `catalog/extract.py` fails closed if a connector lists relations it cannot describe
  (`IncompleteCatalogExtractionError`, `:25-78`). Each connector implements
  `get_queries(hours=24)` returning `end_time, query_text` (`connectors/base.py:184-196`), for
  Snowflake, Databricks, Postgres, ClickHouse, Kyuubi and others.
- **Write and diff:** `catalog/write.py:63-143` and `catalog/diff.py:76-250`.
  - Diffing is per schema: add, update or delete schemas, tables and columns.
  - For tables present in both, only source-owned facts are refreshed (`table_type`, `pk`). "`description`
    is excluded: it is curated in the UI and must survive a re-ingest" (`diff.py:128-156`). Columns
    get the same treatment: only `data_type` and `is_nullable` are updated (`:211`).
  - Deleted tables and columns cascade into their semantics through the FKs.
  - FKs use a `last_seen` sweep in one transaction. PKs are reset and re-added in one transaction
    (`write.py:146-167`).
- **Query logs → usage graph:** `catalog/sql_parse.py`.
  - Each statement is parsed with sqlglot against the catalog. It yields SQL→table and SQL→column
    edges, and column↔column JOIN and UNION edges carrying `refs` (`:40-170`).
  - **Dedup** is two-level:
    - in memory: a table-set index, then gates on node count, joins, unions and column set, then a
      normalised SQL string compare with literals ignored (`:279-346`);
    - against the store: exact text first, then structural candidates pre-filtered the same way
      (`:215-261`, `catalog/query_stats.py`).
    - A duplicate increments `total_counter` and the timestamps rather than inserting.
  - So the ontology learns *observed* join paths and *observed* filter, measure and set expressions
    from real usage. Only the latter feeds SqlAttribute mining.

---

## 4. The "learning loop": what actually exists

Searched for: correction, feedback, certif, usage, learn, promote, approve.

| Claimed input | What the code does | Persisted into ontology? |
|---|---|---|
| Query usage | Query logs are ingested, deduped and counted. Observed JOIN/UNION edges and SQL→Term links feed SqlAttribute mining. **Ranking is off** (§2.4). | Yes, as `sql_query`, `column__join` and `sql_attribute(source='sql')` |
| Human corrections | PATCH Term, ColumnAttribute or SqlAttribute. `modified_by` and `touch` record human provenance. Edits re-embed vectors (`server/terms/router.py:240-257`) and invalidate derived suggestions. Compilation never overwrites them: it skips tables that have Terms, coalesces descriptions, and diff skips descriptions. | Yes, but by preservation, not propagation |
| Certified definitions | Boolean flags plus a rollup badge. **Not consumed anywhere at question time** (§1.4). | Flag only |
| Saved "known good" SQL | `CustomAnalysis` (user-authored name, description and SQL). It is embedded and retrieved per question, and injected as "DOMAIN-SPECIFIC CUSTOM ANALYSES … use or adapt its full SQL directly as your starting point" (`retrieval/text_to_sql/prompts.py:449-451`, `:659-683`). The intent validator is told to treat them as intentional domain logic (`prompts.py:1030`). | Yes. This is the real few-shot memory |
| Org glossary / acronyms | Frontend `acronyms` and `prompts` tables (Prisma), read on every chat request (`server/chat/settings_dal.py`), injected as `domain_rules` / `glossary` (`retrieval/text_to_sql/main.py:161-162`, `:210`, `retrieval/entity_coverage/prompts.py:18-39`). Question extraction reports `used_glossary_names` (`retrieval/entity_coverage/models.py`). | Separate store, not linked to Terms |
| Clarification answers | `retrieval/interactive/clarify.py` asks the user for undefined terms or formulas (prompt `:59-99`). Answers accumulate in `InteractiveSessionState.cumulative_grounded_knowledge` (`retrieval/interactive/state.py:77-78`). | **No. Session-only**; the interactive module imports no DAL |
| Runtime SQL fixes | `SQL_CORRECTION_ERROR` / `sql_correction` reconstruct loop (`retrieval/text_to_sql/agents/sql_execution.py:95-253`, `sql_reconstruction.py:264-297`). | No. Per-request only |

The management skill concedes this: "These are semantic relationship paths, not generation
provenance, source revision, certification history, or version lineage"
(`skills/nvidia-ontology-management/SKILL.md`, "Semantic relationships" section). The setup has no
general result-row writeback (`:44-48`).

---

## 5. Question-time retrieval, grounding, validation

Graph: `retrieval/text_to_sql/text_to_sql_graph.py:435-610`. The nodes are:
`question_intent → question_extraction → retrieve_candidates → (information_agent |
prepare_candidates) → refine_evidence → construct_sql_from_candidates → validate_sql_values →
validate_sql_query → execute_sql_query → check_empty_like_result → format_and_respond`.
Reconstruct and repair loops sit around these nodes, plus an optional KumoRFM prediction branch.

1. **Extraction:** sanitize the question, list `required_entity_name[]` (filterable phrases kept
   whole; numbers and dates omitted), pick one `subject` resolved through the glossary, and report
   `used_glossary_names` (`retrieval/entity_coverage/models.py`).
2. **Retrieval:** `candidates_retrieval.py`, docstring at `:1-13`.
   - For each entity, run a vector search by label: ColumnAttribute (also against the full evidence
     text), SqlAttribute, CustomAnalysis, and one Term for the subject.
   - **Pick the database deterministically:** most distinct entities covered, then hit count, then
     summed distance, then name (`:135-179`). Hits from other databases are then dropped.
   - **LLM relevance filters** (`:200-363`):
     - per entity, "Return the ID of the single best matching candidate … null if none genuinely
       match";
     - for analyses and attributes together, "Keep only candidates that could meaningfully
       contribute … Return the list of IDs to KEEP".
     - If the LLM fails, everything is kept (fail open).
3. **Preparation:** `candidates_preparation.py`.
   - Expand hits into relevant tables and columns via `dal/candidates.py` (each label has its own
     resolver, `:1-21`). An empty `sample_values` is not rendered, because "an empty list … reads as
     'this column has no values', which is a different claim from 'we did not profile it'"
     (`:56-60`).
   - Run an LLM table-relevance filter.
   - Compute `attribute_join_paths` by searching the SEMANTIC_FK graph (`dal/attributes.py:1037`
     `find_join_path`, `:1106` shared-hub bridge, `:898` junction discovery) over the
     `join_path_edge` view (`dal/schema.py:1351-1368`).
4. **Generation prompt** (`prompts.py:327-487`):
   - SEMANTIC HINT is "a strong hint … Never force".
   - SUGGESTED JOIN PATHS are "verified column-level join conditions … every intermediate/bridge
     table and every listed hop is mandatory. Never shorten the path".
   - CUSTOM ANALYSES may be reused wholesale; SQL ATTRIBUTES are "reusable building blocks".
   - Retrieved question/SQL pairs from *other* databases come with a 6-step "transfer the
     construction, not the identifiers" protocol (`:382-431`).
5. **Validation against the ontology and live data. This is where "validate" is actually real:**
   - **Join-path check** (`db_probe/join_path_check.py` docstring): every `ON a=b` in the generated
     SQL is compared with the SEMANTIC_FK graph. Possible verdicts: a different real path exists
     (return the correct hops), a shared hub exists, or no path is known. For the last case it runs
     a live value-overlap probe and only treats near-zero overlap as fabricated.
   - **Literal check** (`db_probe/literal_check.py` docstring): flag only *near-misses* of real
     values (case, spelling, spacing), plus a percent-versus-fraction range heuristic. "A literal
     with no close real counterpart is left alone, because an empty result can be the correct
     answer."
   - **LLM intent validation** (`prompts.py:943-1035`): lenient on joins that follow AUTHORITATIVE
     JOIN PATHS, strict on evidence compliance and projection.
   - **Agentic value validation** with ≤20 read-only probes (`agents/sql_value_validation.py`).
6. **Answerability pre-flight** (`check_answerable`, `retrieval/entity_coverage/agents/coverage.py`):
   - Filter hits by distance, then compute coverage = covered entities / n (`:24-75`).
   - The response includes `coverage ∈ [0,1]`, candidates, and optional `uncovered_entities`
     (`retrieval/entity_coverage/models.py`).
   - This is a deterministic "does the ontology know these words?" score, exposed over MCP
     (`docs/mcp.md` Tools table).
7. **"Provenance with answers":** the output state carries `sql_code`, `sql_tables`, `sql_columns`,
   `custom_analyses_used`, `relevant_tables` and `thoughts_log` (`retrieval/text_to_sql/main.py:80-134`).
   There is no per-answer link to certified definitions or their versions.

The MCP surface is read-only: `ask_question`, `check_answerable`, `search_terms`, `get_term`,
`get_term_columns`, `get_term_sql_attributes`, `get_sql_attribute`, `describe_table`
(`mcp/auto_ontology_mcp/tools.py:64-126`, `docs/mcp.md`). It runs with the caller's own
permissions ("a viewer gets a viewer's answers").

---

## 6. Model interchange YAML (the portable knowledge format)

Schema: `server/model_interchange/schemas.py:48-159`. Logic: `dal/model_interchange.py`. Shape:

```yaml
data_layer:
  databases:
    - id: <uuid>
      dialect: postgres
      schemas:
        - id: <uuid>
          name: public
          database_name: shop
          tables:
            - id: <uuid>
              name: orders
              description: ""
              pk: [order_id]
              type: BASE TABLE
              columns:
                - {id: <uuid>, name: status, description: "", type: text,
                   sample_values: ["open", "closed"], is_nullable: true, is_unique: false}
  foreign_keys: [{source_column_id: <uuid>, target_column_id: <uuid>}]
  joins: [{source_table_id: <uuid>, target_table_id: <uuid>, join_columns: [{...}]}]
semantic_layer:
  terms:
    - id: <uuid>
      name: Purchase Order
      description: ...
      represents: [<table uuid>, ...]
      columns_attributes: [{id: <uuid>, name: Order Status, description: ..., column_id: <uuid>}]
  semantic_fks: [{column_attribute_id: <uuid>, column_id: <uuid>, use_in_join_paths: true}]
  sql_attributes:            # bucketed by provenance
    manual: [{id, name, description, sql, sql_column_is: [<column uuid>], term_id}]
    table: [...]
    sql: [...]
    bridge_table: [...]
  custom_analyses: [{id, name, description, sql, sql_column_is: [...]}]
zones: []
```

Semantics:
- **Identity is everything.** Matching is on `imported_id OR id`. Rows matched by live id get stamped
  with `imported_id` so later imports take the fast path. "Re-importing a document is a no-op and
  importing onto an existing catalog adopts it rather than duplicating it"
  (`dal/model_interchange.py:8-15`, `:776-844`). `imported_id` is non-unique on purpose, since "two
  databases can legitimately import the same source model" (`dal/schema.py:110-118`).
- **One transaction for the whole import** (`:946-997`).
- `replace=true` (the default, `schemas.py:42-45`) deletes in-scope semantics missing from the
  payload. A Term is deleted only if **every** representing table is inside the imported scope
  (`:1223-1322`). The same all-or-nothing scoping is used by reset and by the zone reads.
- `represents` links are rewritten only for tables in scope. Out-of-scope references are skipped,
  not rejected (`:1358-1385`).
- Matched entities are **not updated**. Only created ones get properties (`_resolve_entities_batch`
  create-props only, `:816-842`). The skill confirms this: "replacement may retain existing
  properties instead of updating them" (issue #265) and "may retain an omitted semantic FK"
  (#250) (`publication.md:70-76`).
- **The format omits** certification flags, synonyms, owners, tags, rules, `modified_by`, and
  `description_suggestion`. Governance state does not round-trip.
- An alternative **Apache Ossie** format is supported through an external converter
  (`ossie_nvidia_auto_ontology`). It exports `semantic_model.yaml`, `ontology.yaml` and
  `mapping.yaml`, projecting each Term onto one table (`server/model_interchange/service.py:17-22`,
  `:42`, `:107-157`).

---

## 7. Multi-source reconciliation

Essentially none, despite the README:
- Terms are **table-private**. A name collision is resolved by *qualifying* the name
  (`"Order (db.schema.orders)"`), not by merging or adjudicating (`dal/terms.py:417-516`).
- The only shared-Term case is created by import. Reads defend against it with per-database
  scoping ("the same Term can legitimately be REPRESENTS-linked to tables in two unrelated
  databases … 'Case' in both a reverse-logistics and a labor-certification schema",
  `dal/terms.py:1406-1415`).
- Cross-table linkage comes only through SEMANTIC_FK, and **never across databases**
  (`merge_semantic_fk`'s `_same_database`, `dal/attributes.py:520-555`).
- At question time, "reconciliation" means **choosing one database** by entity coverage
  (`candidates_retrieval.py:135-179`).
- There is no conflict record, no "two definitions disagree" entity, and no canonical-term
  promotion. The modeling skill puts the burden on the operator: "Similar names or equal current
  row sets do not make two concepts equivalent" (`references/modeling.md`, first section).

---

## Transferable patterns

1. **Two-tier model: physical inventory plus semantic layer, linked by typed edges.** A Term
   REPRESENTS an artifact; an attribute IS (HAS_ATTRIBUTE) or REFERENCES (SEMANTIC_FK) a physical
   element. For us, the physical side is repos, services, APIs, routes, DB tables and feature
   flags; the semantic side is product concepts. *Why it works:* meaning can be rebuilt without
   touching the inventory, and the inventory can be re-scanned without losing meaning. *Depends
   on:* stable physical ids and a re-scannable source of truth.
2. **Separate edge kinds instead of a `kind` column**, plus self-describing table names (`a__b`). It
   allows per-relation constraints such as `UNIQUE(attribute_id)` for "one Term per attribute".
   *Depends on:* a small, fixed relation vocabulary.
3. **Append-mostly compiler that never overwrites curated text.**
   - The work list is "unmodeled things only".
   - Descriptions are coalesced, never assigned.
   - Re-scans refresh only source-owned facts (type, pk) and never descriptions.
   - Monotonic flags (a later uncertain LLM pass cannot clear `is_junction_table`).
   - *Why:* human corrections survive automation without a lock system. *Depends on:* a clear split
     between source-owned and curator-owned fields. AO has this only implicitly; we should declare
     it per field.
4. **Human versus machine provenance on the row.** Only an app save sets
   `modified`/`modified_by`; null means "Auto Generated". `tagged_by` xor `rule_id` records who or
   what applied a label. *Cheap, and it answers "who said so?".* We should extend it to agent ids
   and evidence links.
5. **Suggestions kept separate from accepted values** (`description_suggestion` vs `description`),
   cached and invalidated when their inputs change. This is the right primitive for agent-proposed
   changes that need human acceptance.
6. **Evidence cascade for relationships:**
   - declared, then retrieval plus an LLM pick with abstention ("return null if unsure") and an
     id-membership check;
   - then a live-data containment probe;
   - then prune when there is no overlap.
   - The LLM only ever chooses among ids we supplied, and data can veto it. *Depends on:* the
     ability to probe the real system cheaply and read-only (for us: run tests, query an API, grep
     a repo).
7. **Extraction-only prompts for aliases.** "Return verbatim … do NOT infer" keeps the synonym list
   grounded in source text. The same applies to product vocabulary pulled from docs and tickets.
8. **Mining reusable named definitions from observed usage**, with a judge prompt that encodes what
   counts as a business concept (literal thresholds, named sub-populations) and what counts as
   plumbing (`id IS NULL`, `col = col`). For us, the usage logs are PRs, commits, tickets and
   support threads. *Depends on:* structural dedup of usage (a fingerprint pre-filter, then a
   normalized compare) and a usage score that actually works.
9. **Deterministic commit ordering under parallel LLM work** (`_OrderedCommitQueue`). The expensive
   work runs in parallel while identity allocation stays reproducible. This matters if agents
   compile concurrently.
10. **Id-stable interchange with `imported_id OR id` adoption, one transaction, and scoped replace
    with all-or-nothing ownership.** This gives an idempotent, portable knowledge file that can be
    version-controlled in the customer repo. *Depends on:* globally stable ids and an explicit scope.
11. **Question-time grounding as a pipeline:**
    - extract entities and a subject;
    - retrieve by label;
    - pick one scope deterministically by coverage;
    - run an LLM keep-filter;
    - render ontology blocks with explicit authority levels ("strong hint" vs "mandatory hops" vs
      "reuse wholesale").
12. **Post-generation validation against the ontology graph plus live probes.** A join the graph
    does not know is not automatically wrong: the live probe confirms or refutes it, and only
    near-misses are corrected. For agents this maps to "check the generated change against known
    module boundaries and contracts, then probe".
13. **A deterministic answerability score** (covered entities / n, plus the uncovered list) as a
    cheap pre-flight. This is ideal for an agent deciding "do I understand this ticket's
    vocabulary, or must I ask?".
14. **A clarification policy that never asks the user about implementation details.** Rule 1 of
    `_CLARIFY_PROMPT`: ask about the business meaning or formula, never "which column". Ask one
    question at a time, track unanswered topics, and proceed only when nothing remains unresolved.
15. **Polymorphic targets as nullable FKs plus a `num_nonnulls(...)=1` CHECK**, so deletes cascade
    and no grant or label is left dangling.
16. **User overrides of automatic classification are sticky** (`pii_processed`): a removed
    auto-tag is not re-added.

## Weaknesses / things not to copy

- **Certification is decorative.** Nothing reads it at generation or validation time, it does not
  lock edits, a reset deletes it, and it does not round-trip through YAML. If we certify, the
  certified state must (a) be preferred or required in retrieval, (b) block silent machine
  overwrite, and (c) be versioned.
- **No ontology versioning, history or supersession.** Only Alembic and a run log. We need
  versioned assertions with evidence and validity, as AO's own skill asks of operators but the
  product never implements.
- **The learning loop is mostly absent.**
  - Clarification answers and runtime SQL corrections stay in the session and are never written
    back as Terms or definitions.
  - The usage ranking is a known bug that has been neutralized (`_usage_score` returns `0.0`).
  - The acronym glossary lives in a separate frontend table with no link to Terms.
  - Ours should capture corrections as *proposed* ontology changes (the suggestion pattern), with
    provenance.
- **Incrementality is coarse.** "Table has a Term" means the table is never revisited. New columns
  on a compiled table get no attributes and instead fall into the FK-resolution work list (columns
  with neither link), which is wrong.
- **No reconciliation.** Collisions are renamed with a suffix instead of being merged. One Term per
  table, and no IS_A/PART_OF hierarchy, gives a flat glossary that mirrors the physical model
  rather than the business. Do not copy the one-Term-per-table bias: product concepts span many
  artifacts.
- **Denormalised `term_name` on attributes, and `table_id` that is not an FK.** These need manual
  sync on rename (`dal/terms.py:345-413`). Avoid them.
- **Interchange update semantics are broken.** Matched rows are not updated (#265), omitted FKs are
  kept (#250), and governance fields are omitted. If we adopt a file format, the import must be a
  true diff/apply with full-field parity and readback.
- **LLM filters fail open** (keep everything on failure). This is acceptable for recall, but it
  should be explicit and logged as degraded.
- **Prompt-only policy.** Many rules (mandatory hops, never ask about columns) are enforced only
  through prompt wording and re-checked by a further LLM pass. Prefer deterministic checks where
  the ontology can supply ground truth, as their join-path check does.
- **The domain summary is a file** (`.semantic_summaries/<db>.json`) with no producer in the repo.
  It is an un-governed side channel.
- **The vector store is shared across databases** and filtered by metadata. They themselves
  re-validate against the catalog because of past cross-database leaks (`semantic_fk.py:246-251`).
  Prefer physical or tenant isolation for customer ontologies.
