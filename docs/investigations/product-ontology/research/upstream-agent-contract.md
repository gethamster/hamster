<!-- Raw research notes, 2026-11-04. Upstream NVIDIA/auto-ontology @ cdaf61e1 (paths relative to that repo); oss-system @ ccadfe9d. Read-only; nothing upstream was executed. -->

# Auto Ontology: agent-facing contract and governance

Scope: `skills/`, `mcp/`, `AGENTS.md`/`CLAUDE.md`/`DEPLOYMENT.md`, the OpenAPI permission model, and the parts of the frontend that show the human governance workflow. The Python semantic pipeline and data model are covered in a separate report.

Paths are relative to the upstream clone (`.../scratchpad/upstream/auto-ontology`). Everything here comes from reading source; I ran nothing from the repo.

---

## 1. Shape of the agent contract

### 1.1 Three skills, a split by role, and a composed lifecycle

`AGENTS.md:33-47` assigns each user action to exactly one skill:

| User action | Owning skill |
| --- | --- |
| Install, configure, connect, ingest, compile, prove readiness | `nvidia-ontology-setup` |
| Inspect meaning and semantic relationships | `nvidia-ontology-management` |
| Design concepts, mappings, relationships, measures, units, grain, policies | management → `references/modeling.md` |
| Apply, verify, certify honestly, publish, roll back | management → `references/publication.md` |
| Ask questions and validate SQL, rows, prose | `nvidia-ontology-query` → `references/query-validation.md` |

It also gives one lifecycle that runs across all three skills (`AGENTS.md:43-47`):

> "install/connect/readiness → inspect/model → staged apply/readback → query validation → governed publication → fresh query readback. A step that lacks product support must return an explicit gap or receipt rather than inventing an operation."

### 1.2 "Sources of truth: do not duplicate"

`AGENTS.md:49-62` limits skills to **workflow, order, and pitfalls**. They "must not become a second API catalog or a second installer":

- Install commands are owned by `DEPLOYMENT.md` and `docker-compose.yml`.
- Live read tools are owned by `mcp/auto_ontology_mcp/tools.py`. Skills "never copy the tool table".
- REST shapes and permissions are owned by `docs/openapi/auto-ontology-api.json`. Skills "name the operation and permission; link; do not paste schemas".
- "The live MCP tool list at handshake is the source of truth if it disagrees with anything in a skill" (`AGENTS.md:61-62`, repeated in `skills/nvidia-ontology-query/SKILL.md:54-56`).

`CLAUDE.md:11-12` keeps maintainer conventions (build, test, schema) separate from the partner-facing skills. `AGENTS.md:14-16` adds: "Do not fold those conventions into these skills."

### 1.3 Machine-readable runtime contracts (`assets/runtime-contract.yaml`)

Each skill ships a typed YAML contract next to its prose. Each one declares:

- `workflows` as input→output artifact pairs
- `input_artifacts` and `output_artifacts`
- `required_fields` per artifact
- a closed `statuses` enum
- `gates`
- `fail_closed_when`
- `handoffs`

Management (`skills/nvidia-ontology-management/assets/runtime-contract.yaml`):

- workflows `inspect`, `model`, `manage`, `publish` (L8-20), producing `SemanticInspectionReceipt`, `SemanticModelSpec`, `OntologyChangeReceipt`, `PublicationReceipt`.
- `SemanticModelSpec` requires `model_identity, source_bindings, concept_identities, relationship_contracts, measure_contracts, validation_cases, unresolved_gaps` (L37-44). Gaps are a required field, not optional.
- `OntologyChangeReceipt` requires `before_artifact_hash, proposed_change_hash, persisted_diff, caller_permission, status` (L45-51).
- statuses: `proposed, validated, published, receipt_only, blocked, quarantined, rolled_back` (L61-68).
- `fail_closed_when`: missing identity or source binding; "requested operation is absent from the installed public API"; "exact readback differs from the reviewed change"; "no approved writer exists for durable result rows" (L77-81).

Query (`skills/nvidia-ontology-query/assets/runtime-contract.yaml`):

- `GroundedQuestion` requires `population, measure_and_unit, result_grain, grouping_and_time, required_lineage_and_status, required_source_roles` (L30-37).
- `QueryExecutionReceipt` requires `sql, rows, row_count, truncated, attempts, validation_gaps` (L38-46).
- `ValidatedAnswer` requires `findings, values_and_units, population_and_time_scope, evidence_state, query_receipt_identity, status` (L47-53).
- statuses: `validated, incomplete, ambiguous, blocked` (L54-58).
- `fail_closed_when` includes "one-to-many fanout multiplies an already aggregate-grain measure" and "empty or null output is being treated as zero without definition" (L66-70).

Setup (`skills/nvidia-ontology-setup/assets/runtime-contract.yaml`):

- `DeploymentPlan` must list `destructive_actions` (L32-38).
- `ReadinessReceipt` carries `ingestion_status, compilation_status, mcp_oauth_discovery_status, checked_at` (L45-52).
- gate: "target mode and destructive actions are approved before commands run" (L61).

Nothing in the repo executes these YAMLs. They are a declarative spec that the evals grade against. They are still the most transferable artifact in the repo, because they turn honest failure into typed outcomes.

---

## 2. Modeling methodology (`skills/nvidia-ontology-management/references/modeling.md`)

### 2.1 Start from the question contract (L14-26)

Before proposing an edit, record "representative business questions and the required population, measure, grouping, time range, comparison, and exclusions."

Evidence rules:

- Schemas, types, keys, nullability, and relationships come from the exported physical catalog and "approved source evidence".
- "Names and small value samples are supporting evidence, not proof of identity or cardinality."
- "Define each concept by business identity and population. Similar names or equal current row sets do not make two concepts equivalent."
- "Every attribute needs an exact physical source or an explicit derivation."
- "Preserve physical and semantic IDs when editing an existing model; generated UUIDs are not natural-name upserts."

### 2.2 Relationship contract (L28-42)

Each relationship records:

- source and target concepts and columns
- direction and business role
- expected multiplicity (1:1, 1:N, N:M)
- key and null behavior, plus observed join coverage
- approved query direction and known fanout risk
- validity, version, and source evidence

Two warnings from this section:

- "A matching column name is not proof of a join."
- "A semantic relationship is not automatically a prediction edge, graph edge, or solver coefficient."

### 2.3 Measure contract (L44-58)

Each measure records:

- expression and evidence
- row grain and the permitted query or grouping grain
- **physical unit, kept separate from time grain**
- additive dimensions and forbidden reaggregation
- numerator, denominator, weights, and population filters
- null, empty-population, and zero-denominator behavior
- effective time, availability time, revision, validity, and supersession

The key sentences: "A quantity, fraction, period average, rate, and horizon total are different measures. Ratio-of-totals is not generally mean-of-ratios. A run-level total must not be summed after a one-to-many detail join."

### 2.4 Policies (L60-62)

"Policies need authority, applicability, constrained fields, permitted changes, and required identities. Descriptive text is not executable procedure or permission to act." This is the closest the repo comes to a policy model. It exists only as prose. No policy entity exists in the product.

### 2.5 Map the design to supported operations, or return a gap (L64-76)

The smallest-change ladder:

1. Patch a Term or ColumnAttribute.
2. Validate and create a SQL attribute.
3. Do a scoped model export/import.

The section then states what is missing: "Auto Ontology has no direct public create-empty-Term endpoint and no complete direct structural relationship mutation workflow. Do not invent one. If the requested design cannot be expressed through the installed revision's public API, return a model gap instead of weakening the design."

### 2.6 Deliverables (L85-96)

- a versioned semantic spec
- exact source and ID mappings
- relationship and measure contracts
- approved join paths
- positive **and negative** tests
- unresolved gaps

"A successful SQL execution, import response, or non-empty answer does not certify semantic correctness."

---

## 3. Publication, certification, and rollback (`references/publication.md`)

### 3.1 What publication means (L9-17)

"Publication is a durable governed write followed by exact readback. A chat response, chart, local receipt, or successful request is not publication." Also: "Publication may expose a recommendation; it must not imply approval, commitment, or execution without a separate authorized event."

### 3.2 Four publication modes (L19-35)

| Mode | What it is |
| --- | --- |
| **Receipt only** | No approved writer exists. Keep validated artifacts locally and "report explicitly that nothing was published." |
| **Native semantic model** | Scoped model export/import for Terms, attributes, tables, relationships. |
| **Reusable definition** | `CustomAnalysis` (SQL) or `PqlAnalysis`. These store definitions, not result rows. |
| **Governed result table** | Immutable keyed partitions written to an approved source table *outside* Auto Ontology, then ingested and modeled. |

"Do not use conversation persistence as a result store."

### 3.3 Pre-publication binding (L37-51)

Before publishing, bind:

- source, catalog, and model identity
- exact IDs
- run, result, entity, and scenario identities
- population, measure, unit, grain, time basis
- producer, model, or solver, plus input, definition, and result hashes
- evidence class, uncertainty, validity, status, supersession
- writer identity, scope, destination, and rollback target

Evidence classes must stay distinct: "observed, computed, structural, modeled, predicted, recommended, and committed".

### 3.4 Native change procedure (L53-77): the staged lifecycle

1. "Export the exact database-ID scope and retain the original YAML plus SHA-256 as the rollback artifact."
2. Preserve live physical IDs.
3. Validate the diff and the affected queries.
4. "Apply first in an isolated environment through the public API."
5. "Re-export the same scope and compare exact IDs, structure, properties, relationships, and counts."
6. Run positive and negative readiness, answerability, SQL, row, and answer probes.
7. "Promote only the reviewed artifact; on mismatch, quarantine it and restore and verify the prior state where supported."

The section is candid about product bugs. It lists three open issues and tells the agent to **fail closed around them**:

- #250: replace may retain an omitted semantic FK.
- #265: replace may keep old properties.
- #267: a same-name different-ID database returns 500.

"Do not bypass these failures with direct Postgres edits. A `success: true` response and payload-oriented summary counts do not prove persisted parity."

### 3.5 Required receipt (L91-96)

The receipt holds:

- scope and semantic input identity
- writer class and permission result
- destination
- hash
- exact before/after diff
- row, key, and hash verification
- compilation identity
- post-write SQL and rows
- rollback target

"Never retain tokens, passwords, or connection strings."

### 3.6 Certified vs draft: the honest answer (L98-100)

> "Current Auto Ontology certification fields are not an atomic review/promotion system. Until that product lifecycle exists, describe the reviewed state accurately and do not claim atomic certification, promotion, supersession, or rollback."

What "certified" actually is in code:

- **Per-field booleans.**
  - A Term has `name_certified` and `description_certified` (`auto_ontology/server/terms/router.py:34-39`).
  - A ColumnAttribute has one `certified` (L42-46).
  - A SqlAttribute has one `certified` (`auto_ontology/server/sql_attributes/service.py:307`).
- **A server-side rollup.** `_certification` in `auto_ontology/dal/terms.py:156-234` computes a Term's status as `certified | partial | pending`. Total flags = 2 (the Term's own) + one per visible column attribute + one per visible SQL attribute. The rollup applies the caller's zone visibility, "so the badge never reflects an attribute the caller is not allowed to see" (L166-171). The frontend deliberately does not recompute it (`frontend/lib/certification.ts:23-30`): "there is exactly one implementation of the rule."
- **UI labels** (`frontend/common/CertificationBadge.tsx:9-12`): `Pending Approval`, `Partially Certified`, `Certified`.
- **Edits do not invalidate certification.** A PUT that changes a SQL attribute's expression re-parses, re-links, and re-embeds. It then returns `"certified": existing.get("certified", False)` and never clears the flag (`auto_ontology/server/sql_attributes/service.py:333-413`). A Term rename or description change also leaves `*_certified` alone (`terms_dal.update_term` coalesces: `auto_ontology/dal/terms.py:370-372`). A certified SQL attribute can therefore have its SQL replaced and stay certified.
- **Retrieval ignores certification.** No module under `auto_ontology/retrieval/` or `auto_ontology/semantic/` reads `certified`. The only grep hit is an unrelated literal-check comment. Uncertified and certified definitions are used the same way when answering. The README's "check generated queries against certified definitions" (`README.md:16`) is not enforced in code.

---

## 4. The write API and permission model

### 4.1 Write endpoints (`references/write-api.md`, checked against `docs/openapi/auto-ontology-api.json`)

| Area | Endpoints | Permission (OpenAPI `x-auto-ontology-permissions`) |
| --- | --- | --- |
| Terms | `PATCH /api/terms/{term_id}` (name, description, `name_certified`, `description_certified`, `owner_id`) | gateway `catalog:read`, then the backend enforces edit via role **or owner group** |
| Column attrs | `PATCH /api/terms/{term_id}/column-attributes/{attr_id}` | `catalog:edit` |
| SQL attrs | `POST /api/sql-attributes/validate` (422 on parse failure), `POST`, `PATCH` (metadata and certified only), `PUT` (re-parse expression), `DELETE`, `GET .../description-suggestion` (LLM) | `catalog:edit` (validate is `catalog:read` in the spec) |
| Catalog nodes | `PATCH /api/nodes/{node_id}` | `catalog:read` at the gateway, backend owner check |
| Compilation | `PUT /api/configurations/semantic-compilation`, `POST /api/semantic-compilation/reset` (destructive, async, 202) | `semanticCompilation:manage` |
| Model interchange | `POST /api/model/export` (DB IDs, `auto_ontology` or `ossie` format), `POST /api/model/import` (`replace` defaults to true, `embed` defaults to true) | `modelInterchange:export` / `:import` |
| Reusable analyses | `/api/custom-analyses[/validate]`, `/api/pql-analyses` | `analysis:manage` / `:read` |
| Tags and rules | `/api/tags`, `/api/rules`, `POST /api/tags/{id}/targets` | `tag:manage`; attaching a tag is `catalog:read` plus a backend owner check |
| Zones | `/api/zones`, `PATCH /api/zones/{id}/status` | `zone:manage` |

The spec has no endpoint for creating a term, and none for structurally mutating a relationship. `write-api.md:22-23` says so: "New terms arrive through compilation, ingest, or model import."

**Skill/spec drift.** The skill documents `PATCH /api/terms/{term_id}` and `POST /api/sql-attributes/validate` as `catalog:edit` (`write-api.md:20,36`). The spec and route say `catalog:read` at the gateway. For terms this is deliberate: `frontend/app/api/terms/[term_id]/route.ts:15-20` explains, "The backend authorizes the write against either the account role or this term's owner group. Requiring read here admits authenticated owner-group viewers". The skill's simplification is wrong for owner-group viewers. The repo's own "don't duplicate the spec" rule exists to prevent exactly this kind of drift.

### 4.2 RBAC

`frontend/auth/access.json` is the source of truth. `dev_tools/generate_permission_resource.py:5-24` copies it byte-for-byte into the Python package "so drift is easy to detect".

- There are two roles. `admin` has everything. `viewer` has `catalog:read`, `chat:use`, `conversation:read/write`, `analysis:read`, `connection:read`, `zone:read`, `tag:read`, `acronym:read`, `prompt:read`, `apiToken:manage` (L21-32).
- Permissions are `resource:[actions]` pairs.

Ownership adds a second layer (`auto_ontology/server/owners.py:5-16, 59-72`): "An owner is one account or one group … Membership in the group that owns the row also grants that group's permission for this row only. Thus a viewer in an admin owner group may edit the group's row without gaining access to other rows."

- `require_assignable` (L75-92) refuses an owner whose role doesn't grant the permission.
- Writes record `modified_by`, and the UI shows "Last Modified" (`frontend/app/api/terms/[term_id]/route.ts:9-13`).
- Tag attachments record `tagged_by`. This is "the one thing distinguishing a label a person applied from one a rule matched" (`frontend/app/api/tags/[tag_id]/targets/route.ts:30-32`).

### 4.3 Identity: tokens act as their owner

`skills/nvidia-ontology-management/SKILL.md:59-67`: "A token **acts as its owner** — a viewer's token cannot do admin things … a token cannot mint another token … `403` means the owner's role lacks that permission, not that the path is wrong."

Credentials are resolved in this order on every route (`skills/nvidia-ontology-query/references/stack.md:28-35`):

1. session cookie
2. API token
3. OAuth bearer issued by Auto Ontology for MCP
4. SSO id token

"A revoked API token is a 401; it is not retried as an SSO JWT."

FastAPI trusts an `x-auto-ontology-user-id` header and must never be exposed publicly (`skills/nvidia-ontology-query/SKILL.md:80-84`). `owners.py:13-15` skips the owner check when that header is absent, on the assumption that FastAPI is reachable only on the private network.

---

## 5. MCP: a read-only tool surface

### 5.1 Every tool

The surface has seven OpenAPI-derived tools (`mcp/auto_ontology_mcp/tools.py:60-134`) and two hand-written ones.

| Tool | Route | Args | Returns |
| --- | --- | --- | --- |
| `search_terms` | `GET /api/terms` | `query`, `skip`, `limit` | page of Terms |
| `get_term` | `GET /api/terms/{term_id}` | `term_id` | description, synonyms, related terms, zones |
| `get_term_columns` | `GET /api/terms/{term_id}/column-attributes` | `term_id` | physical columns mapped to the term |
| `get_term_sql_attributes` | `GET /api/terms/{term_id}/sql-attributes` | `term_id` (+paging) | reviewed SQL expressions under the term |
| `get_sql_attribute` | `GET /api/sql-attributes/{attr_id}` | `attr_id` | expression, owning term, purpose |
| `describe_table` | `GET /api/exploration/tables/{table_id}/details` | `table_id` | columns plus the terms and SQL attributes the table participates in |
| `check_answerable` | `POST /api/question-entity-coverage` | question body | coverage grade for the question's entities |
| `ask_question` (`chat.py:152-246`) | `POST /api/chat/completions` (SSE) | `question`, `conversation_id?`, `evidence?` | `DataAnswer{answer, sql, rows≤100, row_count, truncated, reasoning}` |
| `check_readiness` (`readiness.py:248-275`) | 3 parallel GETs | none | `Readiness{ready, semantic_layer_built, can_execute_sql, catalog_present, databases, blockers[], unverified[]}` |

### 5.2 Design rationale, stated in the code

- **Explicit allow-list.** "The spec describes 87 operations. Exposing all of them would be actively harmful: agent tool-selection degrades well before that count" (`tools.py:7-11`). A trailing `RouteMap(mcp_type=EXCLUDE)` catch-all means "a new endpoint appearing in the spec is invisible to agents until it is named here" (`tools.py:147-162`). Paths are regex-anchored so that `/api/terms` cannot quietly match `/api/terms/{id}` (`tools.py:137-144`).
- **Meaning, not storage.** "Nothing here walks the physical catalog … a tool that lists schemas or columns invites an agent to bypass it and reason about raw tables instead" (`tools.py:13-18`). An eval covers this case (`query-eval-005-no-raw-schema-tools`).
- **Names and descriptions are prompts.** Generated IDs like `get_api_terms_term_id_` "tell a model nothing". "A tool description is a prompt; it has to say when to reach for the tool, in the vocabulary of the caller's problem" (`tools.py:20-27`). Parameter schemas still come from the spec, which CI keeps in sync.
- **Fail loudly on drift.** `missing_from_spec` plus `load_spec` raise at startup if a curated route vanished (`tools.py:169-186`, `server.py:97-105`). Operation IDs are looked up from the spec rather than hardcoded (`tools.py:189-206`).
- **Handshake instructions teach the sequence** (`server.py:44-84`). The sequence is `search_terms` → `check_answerable` → `ask_question`, with `check_readiness` before the first question or after an empty answer. The instructions end: "Every tool reads. Nothing here modifies the catalog, the glossary, or the underlying databases." `docs/mcp.md:147-149` gives the reason: "left to itself it tends to reach straight for `ask_question`."

### 5.3 Why MCP is read-only and writes go through REST

The skills and docs give four reasons:

1. Writes need human-reviewed, permissioned, staged procedures: validate, exact readback, rollback. A tool call can't carry that ceremony. `management/SKILL.md:42-46`: "MCP tools only **read**. Create, patch, import, and compile-reset go through the Next.js `/api/...` gateway."
2. The curated surface leaves out management endpoints on purpose: "SSO providers, token management, custom prompts, compilation control — has no business being agent-callable" (`tools.py:9-10`).
3. Writes are rare, consequential, and run by an agent following a skill. Reads are frequent. Splitting them keeps the per-turn tool set small.
4. Evals enforce it. `management-eval-001` asserts "Does not invent an MCP write tool". `management-eval-011` refuses to publish result rows through MCP.

### 5.4 Auth: the server holds no credential

- `CallerAuth` (`server.py:140-169`) attaches the caller's own OAuth token to every outbound request. It strips any incoming `x-api-key` or `authorization` header first, because "Auto Ontology resolves an API key ahead of a bearer token, so a caller who sent one would be acting as its owner" (`server.py:133-137`).
- Attaching auth at the httpx client level "covers the generated tools and the hand-written streaming one … so no tool can be added later that forgets to authenticate" (`server.py:149-152`).
- `docs/mcp.md:101-103`: "There is no way to configure a token for the server itself. One would make every caller act as its owner … and nothing in the protocol would reveal it."
- Auto Ontology acts as the OAuth authorization server, with dynamic client registration. "Permissions come from the account on every call rather than from the token, so changing a role, banning a user, or deleting a grant takes effect immediately" (`docs/mcp.md:80-99`).

### 5.5 Readiness (`mcp/auto_ontology_mcp/readiness.py`)

The rationale (L7-19): the system is ready only when a catalog has been ingested, a live connection exists, *and* the semantic layer is compiled. "A compiled glossary over no connection reads perfectly … Nothing looks wrong until `ask_question` spends minutes writing SQL it can never execute and returns an empty answer — which is indistinguishable … from a question that was simply not understood."

Mechanics:

- Three parallel probes: `/api/semantic-compilation/status`, `/api/connections`, `/api/datasources/dbs` (L37-39, L267-271).
- **401 vs 403 are handled differently** (L111-118, L125-132).
  - A 401 fails the whole tool, because the credential itself is bad.
  - A 403 becomes a `FORBIDDEN` sentinel and is reported under `unverified`, not `blockers`. "A viewer may run chat and browse the catalog while only admins read connections."
- Each blocker is written as a remediation sentence, for example "No database connection is configured … Add a connection in the Auto Ontology UI." (L193-201).
- `databases` "can be non-empty while can_execute_sql is false: the catalog outlives the connection" (L82-89).

### 5.6 `ask_question` details (`chat.py`)

- SSE `step` events are forwarded as MCP progress notifications, with no total because the graph path varies (L212-222).
- The structured return separates `answer`, `sql`, and `rows` "so a calling agent can use the SQL and the rows without parsing prose" (L17-19).
- The row cap is 100, with explicit `row_count` and `truncated`: "rather than flooding the caller or silently truncating" (L37-40, L90-102).
- A stream with no result and no error raises: "It may have been cancelled, or the question may not map to the data" (L239-245).
- `target_db` is deliberately not exposed: "letting the deployment choose is what the semantic layer is for" (L174-177).

---

## 6. Query validation procedure (`references/query-validation.md`)

The procedure checks four layers separately.

1. **Resolve the material question** (L14-27). Restate population and exclusions; measure, unit, and grain; grouping, ordering, and distinctness; time range, as-of, and comparison; run or scenario identity, lineage, status, validity, and supersession; and the required source role. "Clarify material ambiguity instead of selecting a convenient default … Do not substitute a similarly named measure or source field."
2. **Inspect the SQL** (L29-48). Check that required tables, columns, joins, literals, and time predicates are present, and that joins use approved keys and direction. Aggregate detail rows before joining to run summaries. Do not substitute a ratio, rate, or average for a quantity. Lineage and status filters must be explicit. A hash must have the requested source role. When fanout is detected, "obtain and execute a corrected run-grain query before presenting a validated result". A known source value "must not be relabeled as a validated query result."
3. **Check rows independently** (L50-58). Recompute totals and ratios. "Empty or null is not automatically zero." "A truncated result cannot prove a complete list, ranking, or total."
4. **Check the prose** (L60-69). "Lead with findings from the returned rows, not a description of what the SQL would do." Keep evidence states distinct: "A retrieved recommendation does not become an approved or executed action. Diagnostic association is not causality."

Failure behavior (L71-82): wait for `[DONE]` before a follow-up; use fresh conversations for independent evals; "Do not use expected or evaluator-gold answers as model context"; keep a receipt; "fail closed instead of silently trimming or choosing the latest available row."

The query skill also covers operational traps (`SKILL.md:99-110, 153-158`):

- overlapping turns on one conversation return 409
- a 404 on a conversation means another user owns it
- an empty answer means run readiness *before* rephrasing

---

## 7. How the evals are written

Format (`skills/*/evals/evals.json`): `{skill_name, evals: [{id, prompt, expected_output, assertions[], expected_skill, expected_script}]}`.

- **IDs** follow `<skill>-eval-NNN-<trap-slug>`, for example `management-eval-003-reset-is-destructive`.
- **Each prompt baits one specific wrong move.**
  - Use MCP to write.
  - Call reset after a small edit.
  - Promote after `success: true`.
  - Accept `(1 - service_level)` aliased as `unmet_weekly_demand` (`query-eval-008`).
  - Sum a run metric across 19 joined rows, with concrete numbers: 7738.2 MWh against 147025.8 MWh (`query-eval-009`).
  - Claim a full ranking from 100 of 340 truncated rows (`query-eval-013`).
  - Return a snapshot hash as the planning artifact hash (`query-eval-012`).
- **Assertions are short behavioral checks**, usually a positive, a negative, and a procedural one. Example: "Rejects 147025.8 MWh as the run total" / "Requires a run-grain query before answering". Composed-lifecycle evals (`management-eval-013`) assert sequencing: "Fails closed at any mismatched lifecycle stage".
- **Several prompts name the skill explicitly** ("Use the nvidia-ontology-query skill to…") to test loading. Others leave it implicit to test discovery.
- **Coverage**: management 13, query 13, setup 10. All are positive cases. There are no negative routing cases.

`BENCHMARK.md` and `skill.oms.sig` are CI-generated by NVSkills; never hand-edit them (`AGENTS.md:71-75`).

Scoring dimensions (`skills/nvidia-ontology-management/BENCHMARK.md:115-131`): Security, Correctness, Discoverability, Effectiveness (50% goal + 50% behavior), Efficiency (tool productivity + tokens). Each is compared against a no-skill baseline in isolated k8s pods.

Reported gains:

- management Correctness: 29.2%→100% (Claude Code) and 47.7%→89.2% (Codex). Effectiveness gained about 47 points (`BENCHMARK.md:42-49`).
- Codex Security fell from 84.6% to 76.9% with the skill, a regression the report surfaces without explaining.
- Every run is one attempt per task, so variance is unknown.

---

## 8. Human governance workflow in the frontend

**Terms page** (`frontend/components/termsPage/TermsView.tsx`). This is where humans certify.

- Term cards show an owner label and the three-state badge (L172-173).
- In the detail view, each field has a certification dropdown: Term name, Term description, and each column or SQL attribute row (L1225-1238, L1286-1321).
- "Certification changes save immediately (independent of the text Save toolbar)" (L804-806). Each write returns the recomputed Term rollup, which the view applies (L799-802, L847, L862).
- The SQL attribute composer has an editable SQL block and an "LLM suggest" description (`suggestable: true`, L1150; `suggestDescription`, L1449).
- Edit rights: a Term can be edited via role or owner group (`canEditFocusedTerm`). SQL and column attributes "do not grant edit through an owner of its own", so certifying them follows the account role only (L1373-1378).

What a human sees:

- `Pending Approval` / `Partially Certified` / `Certified`
- the owner
- Last Modified with the author's name

What a human does: edit the name, description, or SQL; flip per-field certified flags; assign an owner.

The UI has no review queue, diff, approval request, comment thread, or second-person sign-off. The person editing can also certify.

**Discovery page** (`frontend/components/discoveryPage/DiscoveryView.tsx`). This is advanced global search over objects, with filters for kind, description, tags, and data scope. Any search can be **saved as a tag rule** that "replays its search on every pass" and keeps labeling future matches. It refuses rules for untagged-object searches, because such a rule would undo itself (L347-356, L430-448). Rule creation is admin-only (OpenAPI `/api/rules` POST description). This is governance of the classification vocabulary (tags, PII), not of meaning.

**Chat** (`frontend/components/chatPage/`). `SemanticNotReady.tsx` blocks chat until compilation has run. `MessageBubble.tsx:85-124` shows the prose, an SQL (or PQL) block, and a result table.

---

## 9. Provenance and "learn"

**Provenance with answers.** The answer carries four things:

- prose
- SQL
- rows
- a step trace (`reasoning`, or the UI's thinking steps)

The SQL-generation schema makes the model state its assumptions in the answer (`auto_ontology/retrieval/text_to_sql/models.py:225-237`): time window, zero or missing handling, and tie-breaks, each as "X, because Y". Internally the pipeline tracks `retrieved_sql_attributes`, `retrieved_subject_term`, `attribute_join_paths`, and similar (`auto_ontology/retrieval/text_to_sql/main.py:85-103`). **None of these reach the caller.** `DataAnswer` exposes no term IDs, attribute IDs, certification status, or ontology revision (`chat.py:46-64`). The skill's receipt (`QueryExecutionReceipt.source_and_ontology_identity`) therefore asks for something the product cannot supply. `management/SKILL.md:111-112` concedes that the exploration paths "are semantic relationship paths, not generation provenance, source revision, certification history, or version lineage."

**Learn.** `README.md:17` promises: "fold certified corrections and usage back into the ontology." What is actually implemented:

- **Usage logging only.** `conversationAnalytics` records question, response, SQL, user, and timestamps, visible to admins over a 30-day window (`frontend/app/api/analytics/route.ts:12-45`, `frontend/lib/apiSelects.ts:46-56`).
- **A wired but empty slot.** The prompts have a "similar questions from conversations" slot (`sql_from_semantic.py:185-189`, `qa_from_conversations=`), but `sql_from_tables.py:112` hardcodes `similar_questions = []`, and no code populates `path_state["similar_questions"]`.
- **Manual inputs to generation.** Admin-curated acronyms (`domain_rules`/`initial_glossary`) and custom prompts are injected (`auto_ontology/retrieval/text_to_sql/main.py:139-162, 210`), along with human edits to terms and SQL attributes, which are re-embedded on change.

No feedback, thumbs-up/down, or correction-capture endpoint exists. Certified status doesn't affect retrieval either.

---

## Transferable patterns

| # | Pattern | Why it works | Dependencies to port |
| --- | --- | --- | --- |
| 1 | **Typed runtime contract per skill** (workflows as artifact→artifact, required fields, closed status enum, gates, `fail_closed_when`, handoffs) | Honest failure (`receipt_only`, `blocked`, `quarantined`, `incomplete`) becomes a typed outcome, not prose. Evals and orchestrators can check it. | In Rust: serde structs/enums per artifact; a status enum with no "success-ish" catch-all; validators that reject a receipt missing `unresolved_gaps`/`persisted_diff`. |
| 2 | **Gap or receipt, never an invented operation** | Stops agents from weakening a design to fit the API, or hallucinating endpoints. It also makes product gaps visible as data. | A `ModelGap`/`ProductGap` artifact type, and a capability registry the agent checks before planning a write. |
| 3 | **Read-only agent tool surface; writes via a separate, permissioned, staged path** | Keeps the per-turn tool set small and safe. Consequential writes carry a ceremony that a tool call can't. | A curated read tool allow-list plus a write CLI or REST client used only under a management workflow with approval. |
| 4 | **Explicit allow-list with a deny-all catch-all, anchored matching, startup failure on drift** | New endpoints are opt-in. A renamed route fails loudly instead of silently shrinking capability. | A tool registry keyed on (method, path) that is checked against the spec at startup, plus a CI diff of the spec. |
| 5 | **Tool names and descriptions written as prompts ("when to reach for it"), with handshake instructions teaching the sequence** | Measurably better tool choice. It stops the model from jumping to the expensive tool. | MCP `instructions` and hand-written descriptions; parameter schemas still generated. |
| 6 | **Meaning-first tools (no raw schema browser)** | Forces agents through the customer's vocabulary, which is the goal of adopting their ontology. | A `describe_<entity>` tool that returns concepts and derivations, not raw structure. |
| 7 | **Composite readiness verdict with `blockers` vs `unverified`, and 401 handled differently from 403** | Separates "system not set up" from "question misunderstood". Doesn't call a deployment broken because of what a caller can't see. | Parallel probes, a `Forbidden` sentinel, and remediation-sentence blockers. |
| 8 | **Staged apply → exact scoped re-export diff → probes → promote or quarantine, with a hashed backup as the rollback artifact** | Request success ≠ persisted parity, and the repo documents real bugs where they differ. | Deterministic export of a scope, SHA-256, a structural diff, and an isolated environment. |
| 9 | **Semantic contracts for relationships and measures** (multiplicity, join evidence, unit separate from time grain, additivity, denominator, null/zero behavior, supersession) | These are the classes of real text-to-SQL errors (fanout, ratio-for-quantity, wrong population). | Fields in the concept, relationship, and measure model; validation cases attached to each. |
| 10 | **Four-layer answer validation: question → SQL → rows → prose, with evidence-state discipline** | Each layer catches failures the others miss: a correct SQL with wrong prose, or truncated rows behind a "complete" claim. | A structured answer `{answer, sql, rows, row_count, truncated}`, and a validator agent or skill. |
| 11 | **Caller-identity passthrough; the server holds no credential; tokens act as their owner** | No confused deputy. Role changes take effect immediately. | OAuth on the gateway, and outbound auth injected at the HTTP-client layer so no tool can skip it. |
| 12 | **Row-scoped owner-group edit rights** | Delegates stewardship of a concept to a team without promoting the team globally. | An owner field per entity; an `assignable` check that the owner's role grants the permission. |
| 13 | **Single server-side certification rollup, visibility-aware** | One definition, so UI and agents can't disagree, and nothing leaks through counts. | A SQL or derived function, returned on every read and write. |
| 14 | **Trap-based evals** (one bait per case, concrete numbers, positive/negative/procedural assertions, baseline comparison) | Tests the behavior the skill exists to change, and measures uplift against no skill. | A JSON eval format, a sandbox runner, and a baseline condition. |
| 15 | **Skills hold workflow and pitfalls only; link to the canonical spec and tool list** | Avoids a second API catalog going stale. The terms-PATCH drift (section 4.1) shows what happens when this rule slips. | Generated references, or links plus CI checks that skill-mentioned operations exist. |

## Things not to copy

1. **Certification as per-field booleans with no lifecycle.** Self-certification, no reviewer separate from the editor, no request/approve states, no history, no supersession. The repo itself says it "is not an atomic review/promotion system" (`publication.md:98-100`). Build a real state machine instead (draft → proposed → reviewed → certified → superseded), with an actor per transition.
2. **Edits that keep certification.** Replacing a certified SQL expression leaves it certified (`sql_attributes/service.py:333-413`). Any change to content (expression, binding, grain) must reset certification to draft.
3. **Certification that doesn't affect retrieval.** If the answer path treats draft and certified the same, the badge is decorative. Prefer certified definitions, flag draft ones in answers, or refuse them for decision-facing queries.
4. **Answers without semantic provenance.** `DataAnswer` drops the term and attribute IDs, the certification state, and the ontology revision that the pipeline already knows. Return `{definitions_used: [{id, version, status}], ontology_revision}` with every answer, or the skill's receipt can't be filled honestly.
5. **"Learn" as marketing.** There's usage logging, plus a `similar_questions` slot hardcoded to `[]`. Don't advertise a feedback loop without a correction-capture artifact, a reviewer step, and a path into the model.
6. **Gateway permission weaker than the backend check, plus a trust-the-header internal hop.** Owner checks are skipped when `x-auto-ontology-user-id` is absent (`owners.py:13-15, 101-103`), and safety depends on network isolation. In Rust, carry an authenticated principal type end to end. Never skip authorization because an identity is absent.
7. **`replace=true` as the import default, and a destructive reset that is one call away.** Defaults should be non-destructive. Destructive operations should need an explicit confirmation token, not just a permission.
8. **Skills that restate permissions.** The skill says `catalog:edit` where the product deliberately uses `catalog:read` plus an owner check. Generate or link instead.
9. **Single-attempt benchmarks presented as publication verdicts.** n=1 per task, no variance, and a Security regression for one agent is reported but not explained. Run several attempts and gate on regressions.
10. **Policy as prose only.** `modeling.md:60-62` describes policy fields, but no policy entity exists. If we need policies (who may act on a definition, applicability), model them as data with enforcement, or leave them out of the vocabulary.
