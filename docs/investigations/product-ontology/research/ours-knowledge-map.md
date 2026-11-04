<!-- Raw research notes, 2026-11-04. Upstream NVIDIA/auto-ontology @ cdaf61e1 (paths relative to that repo); oss-system @ ccadfe9d. Read-only; nothing upstream was executed. -->

# Supabuild/System knowledge and learning: a map of what exists

> **Note (added after review):** §2.2 describes main's legacy Postgres memory. Private memory is being replaced on `maxtuzz/remember-forget-dreaming` (ADR 0011, `77e2b30e`); see [03-supabuild-today.md](../03-supabuild-today.md) §5. The `items`/`results` mismatch in knowledge recall is still present on that branch (`apps/agent/src/memory.rs:230`).

Scope: a read-only map of how knowledge is stored, related, selected, accepted, learned from and put into prompts today. It is meant to tell an auto-ontology adoption plan exactly which modules would change. All paths are relative to the repo root `/Users/maxtuzz/orca/workspaces/oss-system/auto-ontology`. "S" is short for `apps/studio/server/src`, "A" for `apps/agent`.

ADRs 0006, 0007, 0008 and 0010 are cited throughout the code but are not in this repository. No `adr` directory or file exists, so the code comments and `apps/studio/docs/*.md` are the only written contract here.

---

## 0. One-paragraph summary

Team knowledge is a **per-project bundle of OKF Markdown concept files**, each with YAML frontmatter and a `supabuild:` extension block. Publication is always a **complete snapshot**: S3-versioned objects plus a JSON manifest, with only heads and receipts in Postgres. Each snapshot is an immutable **revision UUID**. Everything else is derived on read from one exact revision and never persisted: graph, backlinks, BM25 index, standing and lifecycle. Selection for delivery is **deterministic and structural**. It follows binding edges (`constrained_by`/`depends_on`/inverse `constrains`), exact `applies_to` key matches, and method scope. BM25 only ranks supporting material, picks relevance seeds, and admits unscoped accepted records. There are **no embeddings** in the live path; that is legacy pgvector scaffolding only. **Learning** is entirely agent-authored. The Chief agent is told by a skill to write a `type: Lesson` file with `capture_id`, `source` and `applies_to`, and the server only validates those fields. Nothing captures corrections automatically. A human accepts, rejects or retires the lesson in Studio, and an accepted lesson binds to delivery by `applies_to` scope. Domain vocabulary has no first-class home. The closest things are free-form `type` strings, free-form `rel` strings, `applies_to` keys, and `features/`-folder documents.

---

## 1. Knowledge format and server-side store (`S/knowledge_files/`)

### 1.1 `okf.rs`: the codec and the `supabuild` extension (256 lines)

- `pub const EXTENSION: &str = "supabuild";` (okf.rs:7).
- `enum Status { Proposed, Accepted, Rejected, Superseded, Retired }` (okf.rs:12-19). Agents may only author `Proposed`. The other states are written by human acceptance (doc comment okf.rs:9-10).
- `standing(status)` (okf.rs:44-51) maps a status to a reader-facing class: `accepted`, `proposed`, `historical` (rejected, superseded or retired), or `reference` when the file has **no status**. A plain Markdown document with no `supabuild.status` is therefore "reference" material.
- `struct Concept { kind, title, status, applies_to: Vec<String>, links: Vec<Link>, rationale, capture_id, sources: Vec<String>, body }` (okf.rs:61-73). `struct Link { rel: String, target: String }` (okf.rs:54-58). The target is a stable UUID or a bundle-relative path.
- `is_method_like(kind)` returns true for `method` or `lesson`, case-insensitively (okf.rs:76-78). The comment reads "Lessons and methods are applied to delivery by scope, not as decisions."
- `parse()` (okf.rs:109-179):
  - The top-level `type` is required and free-form (okf.rs:111-117).
  - `title` comes from frontmatter, falling back to the first `# ` heading.
  - An unknown `supabuild.status` is rejected (okf.rs:129-132).
  - `supabuild.links` is parsed by `valid_rel` (okf.rs:181-187). Any `[a-z_-]{1,64}` rel string is accepted, so **the relation vocabulary is open**.
  - `supabuild.supersedes` (a string or list) becomes `rel: "supersedes"` links (okf.rs:151-157).
  - Relative `.md` Markdown links in the body become `rel: "references"` links through `markdown_links` (okf.rs:158-163, 190-204).
  - `applies_to` and `source` accept a single string or a list (`strings()`, okf.rs:96-107).
  - `capture_id` must be a non-empty string (okf.rs:171-175).
- Other top-level keys are preserved but not modelled. `id` is read only by the agent and is not in `Concept`.
- `with_lifecycle(content, status, fields)` (okf.rs:232-250) rewrites only `supabuild.status` plus the given fields, preserving all other frontmatter. `compose()` (okf.rs:253-256) re-encodes the document.

Example shape, from the agent test at A/src/knowledge_files.rs:980:

```yaml
---
id: 7c3e…
type: decision
title: "Keep checks"
supabuild:
  status: accepted
  applies_to: reviewer-settings
  rationale: long
  links: [{rel: constrained_by, target: decisions/x.md}]
  supersedes: <id>
  capture_id: <lesson only>
  source: [<evidence ref>]
  decided_by / decided_at / decided_revision / decision_note   # System-written
  retired_by / retired_at / retired_revision                    # System-written
  superseded_by / superseded_at                                 # System-written
---
```

### 1.2 `mod.rs`: publish, read and authority (880 lines)

The module doc says it plainly: "Filesystem OKF knowledge: the only store for documents, decisions and the graph. PostgreSQL stores only heads/receipts and exact S3 references, never file bytes." (mod.rs:1-2).

- Wire types (mod.rs:32-66):
  - `File{id,path,content}`
  - `Publish{operation_id, expected_revision, files}`
  - `Manifest{schema_version:1, project_id, revision, parent_revision, files:[ManifestFile{id,path,object:ObjectRef}]}`
- **`validate(files)`** (mod.rs:74-128) checks the following:
  - 1 to 128 files, at most 1 MiB in total.
  - Each path is unique and relative, ends in `.md`, and contains no `..`.
  - Each id is unique.
  - Reserved `index.md` and `log.md` are refused. These are OKF bundle metadata names that this endpoint does not publish (mod.rs:99-103).
  - Frontmatter has a non-empty `type`.
  - It then calls `lessons()`.
- **`lessons(files)`** (mod.rs:133-159) applies the ADR 0010 rules to every `type: Lesson` file:
  - `capture_id` is required.
  - `applies_to` and `source` must both be non-empty.
  - A `capture_id` may appear at most once across the snapshot (Conflict). Every publication is a full snapshot, so this makes the rule corpus-wide.
- **`lifecycle_guard(base, files)`** (mod.rs:163-185) protects decided files:
  - Any decided file (status other than proposed) must be present with identical bytes.
  - A new or changed file may not claim a non-proposed status.
- Operations dispatched by `execute_authorized` (mod.rs:413-476):
  - `knowledge.publish`, `knowledge.accepted`, `knowledge.search|list|get|neighbors` (handled in `retrieval.rs`), `knowledge.context` (`context::prepare`), and `knowledge.read`.
  - `knowledge.draft` is native-only (mod.rs:381-383). It goes to `drafts.rs`.
- **`publish()`** (mod.rs:478-562) runs in this order:
  1. Authorize `edit`.
  2. Run `validate`.
  3. Take an idempotency fingerprint of the request.
  4. Lock `knowledge_file_heads … FOR UPDATE`.
  5. Replay on a matching `(project, actor, operation_id)`.
  6. Compare-and-swap `expected_revision == head`.
  7. Load the base, then run `authorize_changes` (per-file `edit` on `resources` rows) and `lifecycle_guard`.
  8. PUT each file to `projects/{p}/files/{id}`.
  9. `write_manifest` writes `projects/{p}/manifests/{rev}.json` (mod.rs:573-603).
  10. Re-authorize.
  11. `commit_head` inserts a publication row, updates the head, and calls `artifacts::refresh` (mod.rs:605-622).
- **`apply_system_tx()`** (mod.rs:649-742) is the System-authored path used by acceptance, request scopes and delivery results. It upserts by stable ID over the current head, keeps the other files' exact object versions, runs `validate(&all)`, and makes no `lifecycle_guard` call.
- **`load_unchecked()`** (mod.rs:793-840) resolves revision to manifest_ref (DB), reads the manifest (S3), checks its identity, then reads every file at its exact version.
- Authority model:
  - `Authority{actor, org, project, grant?, native?}` (mod.rs:199-216).
  - `authorize` (mod.rs:217-254) checks the live grant, the automation context and audience read.
  - `authorize_file` (mod.rs:269-302) applies per-file policy through a `resources` row of `kind='document', data.format='okf'`, but only when one exists. Files without a resource row are governed by project policy alone.
  - `filter_snapshot` (mod.rs:304-319) drops unreadable files.
- An HTTP surface for agents with a grant token lives at `/api/v1/knowledge/{operation}` (mod.rs:843-880).

### 1.3 `storage.rs`: S3 with mandatory object versioning (130 lines)

- `Storage::configured()` reads `SYSTEM_KNOWLEDGE_S3_{ENDPOINT,BUCKET,REGION,ACCESS_KEY,SECRET_KEY}` and allows only HTTPS or loopback (storage.rs:29-67).
- `ObjectRef{store,key,version,sha256}` (storage.rs:14-19).
- `put` refuses a bucket that returns no version ID (storage.rs:77-82).
- `read` fetches the exact version and verifies sha256 (storage.rs:100-129).
- **Storage model in short:** files and manifests are immutable S3 object versions, and a revision is a manifest. Postgres holds `knowledge_file_heads` (pointer), `knowledge_file_publications` (revision DAG via `parent_revision`, plus receipts) and decision receipts. There is no git, no local filesystem store, and no database copy of content.

### 1.4 `graph.rs`: the derived graph and BM25 (313 lines)

The file comment calls it "a rebuildable cache: nothing here is persisted or authoritative" (graph.rs:1-2).

- `Node{id,path,content,concept,terms,length}`, `Edge{from,to,rel}` and `Graph{revision,nodes,edges,dangling,document_frequency,average_length}` (graph.rs:9-47).
- `tokens()` and `stem()` (graph.rs:54-77) implement a stop-word list and a naive suffix stripper (`ing|ers|ies|es|ed|s`). There are no synonyms and no domain lexicon.
- `Graph::build()` (graph.rs:80-156):
  - Term weights (graph.rs:95-103): path ×1, **title ×3**, kind ×1, **applies_to ×3**, rationale ×1, body ×1.
  - Edge resolution: try UUID first, then the relative path (graph.rs:126-131).
  - Unresolved targets are recorded in `dangling` rather than guessed (graph.rs:139). Self-links are dropped.
- `search()` (graph.rs:163-187) is BM25 with k1=1.2, b=0.75 and an optional standing filter.
- `traverse()` (graph.rs:205-249) is a bounded BFS over in, out or both directions, with an optional relation filter. It reports `limit_reached` and `depth_reached`.
- `summary()` (graph.rs:251-266) returns `id, path, revision, type, title, status, standing, appliesTo`.
- `links()` (graph.rs:285-291) returns outgoing edges, backlinks (incoming edges) and unresolved targets.
- `cached()` (graph.rs:297-313) keeps a per-process LRU of 16 entries keyed by `(project, revision)`.

### 1.5 `retrieval.rs`: lookup, search, list, get and neighbors (193 lines)

- `graph_at()` (retrieval.rs:49-83) caches only the caller-independent graph. When the caller cannot see every file, it rebuilds a filtered graph, so neither backlinks nor BM25 leak private files.
- `knowledge.search`: query up to 2000 characters, limit clamped to 1-50, results carry `score` and `snippet` (retrieval.rs:93-123).
- `knowledge.list` filters by `types` and `standing` (retrieval.rs:124-147).
- `knowledge.get` returns content, rationale and `links` (retrieval.rs:148-162).
- `knowledge.neighbors` allows depth 1-4 and limit 1-100 (retrieval.rs:163-190).
- Standings: `["accepted","proposed","historical","reference"]` (retrieval.rs:46).

### 1.6 `selection.rs`: deterministic required-guidance selection (321 lines)

This is the core of "how knowledge is chosen for a delivery". The doc header (selection.rs:1-17) is normative:

- `BINDING = ["constrained_by","depends_on"]` (seed to target) and `INVERSE_BINDING = ["constrains"]` (target to seed) (selection.rs:25-27).
- `supersedes` is lifecycle. A superseded target resolves to its **single** accepted replacement through `effective_replacements` (selection.rs:127-148).
- `references` and **every other relation** are supporting context, never policy.
- `MAX_DEPTH = 4` and `MAX_REQUIRED = 64` (selection.rs:29-32).
- `enum Gap { MissingOrUnreadable, NoEffectiveGuidance, MultipleReplacements, TraversalIncomplete, RequiredOverflow }` (selection.rs:35-58).
- `Selection{required, methods, excluded_methods, dependencies, pending_constraints, unresolved}` (selection.rs:67-80). `complete()` returns true when `unresolved` is empty.

`select(graph, seeds, request_terms, relevant)` (selection.rs:192-321) runs in two phases.

1. **Binding closure** (selection.rs:206-271). It walks out from the seeds (accepted seeds are required themselves). For each target status:
   - Accepted: required, and the walk continues.
   - Proposed: goes to `pending_constraints` and is shown but does not bind.
   - Superseded, rejected or retired: replaced by its single accepted replacement, otherwise a gap.
   - No status (reference): goes to `dependencies` and the walk continues.
   - Dangling binding links become `MissingOrUnreadable` gaps.
2. **Applicability scan** over every accepted node (selection.rs:272-302):
   - `key_match` (selection.rs:110-123) matches an `applies_to` key in one of two ways:
     - (a) The key equals, after trimming and lowercasing (`normalize`), one of the seeds' own `applies_to` keys ("seed").
     - (b) **Every token of the key appears in the request text tokens** ("request").
   - Otherwise:
     - A `kind == "method"` with no `applies_to` binds all work ("general").
     - An accepted non-method with no `applies_to` that BM25-matched the request binds as `unscopedRelevant` (selection.rs:290-297).
     - A method or lesson whose keys did not match goes to `excluded_methods` ("scopedElsewhere").
   - The `Builder.require` function (selection.rs:175-188) routes method-like kinds to `methods` and everything else to `required`, keeping at most 4 reasons each.
   - More than 64 records yields a `RequiredOverflow` gap.

**What `applies_to` matches against:** opaque string keys. A key matches the seed documents' own `applies_to` values after normalization, or the request text by an all-tokens-present lexical test. There is no taxonomy, hierarchy, synonym or entity resolution. `reviewer-settings` matches a request containing both "reviewer" and "settings", after stemming.

### 1.7 `context.rs`: context package and delivery binding (410 lines)

- `prepare()` (context.rs:108-303) handles `knowledge.context {request, revision?, seeds?}`:
  - Request up to 8000 characters, at most 20 seeds (context.rs:20-32).
  - BM25 over the request, top 50 hits. A hit is relevant when its score is at least `FLOOR=1.5` and at least `0.35 × top` (context.rs:127-133).
  - **Seeds** are the explicit seed IDs plus **every relevant accepted or reference document that is not a decision and not method-like** (context.rs:137-158). Feature, scope and note documents therefore become seeds by text relevance alone, and their binding links then apply.
  - Calls `selection::select`. Required excerpts share a 24,000-character budget, shortened to fit but never dropped (context.rs:24-26, 160-161).
  - Output: `applicableDecisions` (each with `pendingReplacements`), `method`, a `selection` report (with a `relations` legend), `openProposals` (max 8), `documents` (max 6), `historical` (max 6) and a `guidance` instruction string (context.rs:286-298).
  - **Open questions** come from `team_questions` joined to `workspace_threads` (SQL at context.rs:237-261), lexical overlap above 0.
  - **Related work** comes from `team_work` (context.rs:262-285), overlap of at least 2 tokens.
- `bind(state, grant, scope, request)` (context.rs:341-410) is the delivery-binding path:
  - The scope must be `Accepted` (context.rs:351-356).
  - Calls `prepare` with `seeds:[scope]` and the request plus scope text, truncated to 8000 characters.
  - **Refuses with Conflict when `selection.complete` is false** (context.rs:378-380), built by `incomplete()` (context.rs:314-336).
  - Returns pins `{revision, scope, decisions[], method[], selection}`, each pin carrying `fileId` and `contentSha256` (`pin()` at context.rs:305-311).

### 1.8 `acceptance.rs`: human decisions (357 lines)

- `Decide{file_id, revision, action: accept|reject|retire, rationale}` (acceptance.rs:12-20).
- `decide_tx()` (acceptance.rs:32-176):
  1. Refuses any external agent grant (acceptance.rs:42-44).
  2. Requires `approve` on the project and on the file.
  3. Replays by operation_id.
  4. Loads the **reviewed revision**. `apply_system_tx(expected=Some(revision))` refuses when the head has moved (mod.rs:679-683).
  5. Only `Proposed` can be accepted or rejected, and only `Accepted` can be retired (acceptance.rs:92-104).
  6. Writes `decided_by/at/revision` (or the `retired_*` fields) plus `decision_note` into the frontmatter (acceptance.rs:105-122).
  7. On accept, every currently accepted target of the proposal's `supersedes` edges is rewritten to `Superseded` with `superseded_by/at` (acceptance.rs:125-144).
  8. Inserts a `knowledge_file_acceptances` receipt with `applicability = applies_to.join(",")` and clears `knowledge_file_proposals` for the thread (acceptance.rs:162-172).
- `accept()` is the thread command `accept_knowledge` (acceptance.rs:194-218), wired through `S/workspace/commands.rs:282,325-336`.
- `propose()` is the thread command `propose_knowledge` (acceptance.rs:272-316, commands.rs:337-338). It brings an exact proposed file and revision to a thread for review.
- `current(…, applies_to)` (acceptance.rs:221-255) lists accepted records, optionally filtered by **exact string equality** on one `applies_to` key. Note that this differs from selection's normalized matching. It backs `knowledge.accepted`.
- `receipts()` (acceptance.rs:258-262) and `proposals()` (acceptance.rs:318-357) are the other two read functions.

### 1.9 `drafts.rs`, `artifacts.rs`, `request_scope.rs` and `studio.rs`

- **drafts.rs** (126 lines) stores per-conversation draft checkpoints:
  - Objects under `projects/{p}/drafts/{conversation}/{id}/`, recorded in a `knowledge_draft_checkpoints` row.
  - `save` and `restore`, where restore returns the latest checkpoint and filters unreadable files (drafts.rs:42-121).
  - The draft tree's identity is the Chief conversation (drafts.rs:2-4). Drafts are never published by this path.
- **artifacts.rs** (298 lines) binds thread artifacts to OKF files:
  - `KINDS = ["brief","criteria","plan","document","decision","scope"]` (artifacts.rs:8).
  - `link_in_transaction` creates a `resources` row (`kind='document', data.format='okf'`, carrying the bound revision and sha) and a `workspace_artifacts` row (artifacts.rs:17-83).
  - `refresh()` runs on every head move (artifacts.rs:86-120). It advances the revision, sha, path and title, or marks the artifact deleted.
  - `frozen_brief()` (artifacts.rs:238-264) returns a thread's brief body at a recorded revision.
- **request_scope.rs** (187 lines) handles a small delegation without a `scopeId`:
  - Publishes `scopes/{slug}-{id8}.md` with `type: scope`, `supabuild.status: proposed, origin: delegation-request` (draft at request_scope.rs:59-72).
  - The file id is deterministic from sha256 of the delegation key (request_scope.rs:28-37).
  - If the member holds `approve` and the delegation is not unattended, it auto-accepts with rationale `"acceptance: automatic-from-request"` (request_scope.rs:16, 127-164).
- **studio.rs** (530 lines) is the human REST surface (studio.rs:13-27):
  - `GET …/knowledge/search` and `GET|POST …/knowledge/documents`.
  - `GET|PATCH …/knowledge/documents/{id}`.
  - `POST …/knowledge/decisions`.
  - Human-created documents default to `type: Reference` at `documents/{id}.md`, and imports have lifecycle claims stripped (studio.rs:54-104).
  - Edits are allowed only on `None` or `Proposed` status (studio.rs:213-218).
  - `document()` adds `history`, `receipts`, `canDecide`, `canEdit` and `contributors` (studio.rs:356-411).

### 1.10 MAP.md generation (agent side, not server)

MAP.md is produced **in the sandbox** by `materialize()` (A/src/knowledge_files.rs:137-190) whenever the published revision marker changes.

- It writes a table `| Path | Type | Status | Applies to | Title |` for every published file into `/workspace/knowledge/MAP.md`, plus `published/.revision`.
- `frontmatter()` (A/src/knowledge_files.rs:193-215) is a **line-based flattener**. It takes the first occurrence of each key at any indentation, single-line scalars only. As a result:
  - A list-form `applies_to:` (block sequence) shows as blank.
  - `[a, b]` shows literally.
  - Nested `supabuild.status` is picked up because indentation is trimmed.
  - Any new ontology fields would need explicit handling here to appear in MAP.

---

## 2. Agent side (`apps/agent`)

### 2.1 `A/src/knowledge_files.rs` and the tool `system_knowledge_files` (1107 lines)

- Disk layout constants (knowledge_files.rs:15-21):
  - `/workspace/knowledge-copy.json` (working-copy state)
  - `/workspace/knowledge/published` (exact revision, read-only by convention)
  - `/workspace/knowledge/drafts`
  - `/workspace/knowledge/MAP.md`
- `enum Input` (knowledge_files.rs:22-58) has these actions: `read, list, search{query}, move{id,path}, delete{id}, reconcile, suspend, accepted{applies_to?}, edit{id,path,content}, checkpoint{operation_id}, save{operation_id}`. The JSON schema is at knowledge_files.rs:61-71.
- `execute()` (knowledge_files.rs:302+) runs in this order:
  1. Takes a per-session mutex.
  2. **Thread minions are limited to `read/list/search/accepted/suspend`** (knowledge_files.rs:318-331).
  3. Maps the action to a capability (`knowledge.draft`, `knowledge.publish` or `knowledge.read`).
  4. Acquires an operation lease.
  5. `accepted` calls the server's `knowledge.accepted` and writes the bytes to `/workspace/accepted/{revision}/{id}.md`, then verifies them (knowledge_files.rs:369-402).
  6. Otherwise it loads or restores the working copy: draft restore first, else `knowledge.read` (knowledge_files.rs:404-457).
  7. Always re-reads `knowledge.read` and runs `materialize` (knowledge_files.rs:474-477).
  8. `rescan()` (knowledge_files.rs:219-283) picks up files Chief wrote with `write_file`. The stable id comes from frontmatter `id`, else the previous path, else a new UUID.
- `checkpoint` (around knowledge_files.rs:755-815) is the only publication path. It sends `knowledge.publish {operationId, expectedRevision: copy.revision, files}` with the whole tree. The pending request is stored for an identical retry, and a 409 marks it rejected.
- `save` sends `knowledge.draft save` (knowledge_files.rs:605-621). Edit, move and delete also `autosave` with a digest-derived operation id (knowledge_files.rs:287-300).
- `reconcile` uses `merge_files` (knowledge_files.rs:873-918), a three-way merge by stable id that refuses overlapping edits.
- The search action is a substring grep over **drafts only** (knowledge_files.rs:628-659).
- Other tool payload types in the same file: `Delegate{operation_id,title,message,scope_id?,references[]}` (around knowledge_files.rs:930-945) and `ContextRequest{request, seeds[]}` (around knowledge_files.rs:948-955).
- Tool registration in `A/src/capabilities.rs`:
  - `system_knowledge_files` → `knowledge.read` (capabilities.rs:350-356).
  - `system_team_delegate` and `system_knowledge_context` are Chief-only (capabilities.rs:357-372).
  - `knowledge_search`, `knowledge_get`, `knowledge_neighbors`, `goals_list` and `goals_get` are at capabilities.rs:464-495.
- Chief's file tools `read_file/grep/glob/write_file` are enabled for the knowledge tree (A/agent/tools/*.rs:1-2). Chief has no shell.

### 2.2 Memory: `A/src/memory.rs` (196 lines) and `A/agent/memory/studio.rs`

- `StudioMemory` is registered as Chief's Adam memory provider with principal scope and session visibility (agent/memory/studio.rs:1-10).
- `recall()` (memory.rs:24-110) runs at every turn start, using the last user text truncated to 1500 characters, and after compaction:
  - Calls `memory.recall {limit:20}` for actor-private facts.
  - In parallel, calls `knowledge.search {query, limit:5}` when the capability exists and this is not automation.
  - Shares a 12,000-character budget between them.
- **Probable latent bug:** the knowledge branch reads `result["items"]` with fields `body/version/sourceResourceId/sourceVersion` (memory.rs:84-95). The current `knowledge.search` returns `{"revision","results":[…summary,score,snippet]}` (retrieval.rs:114-122, mod.rs:258). So **per-turn knowledge recall likely injects nothing today**. The fields match the legacy `intelligence_records` shape. This matters for ontology injection, because it is the natural "always-on glossary" seam.
- Capture is deliberately absent (memory.rs:142-143): "turns aren't facts". Facts are written only through `memory.remember`.
- Server side, `S/intelligence/memory.rs` (438 lines):
  - `memory.recall` (memory.rs:30-73) is Postgres FTS (`websearch_to_tsquery`) over `intelligence_records` joined to `intelligence_memory` for the owner. Explicit facts come first. The scope is `actor_private`.
  - `memory.remember` (origin `explicit|inferred`) is allowed only when the audience is the owner alone (memory.rs:75+, insert at :162).

### 2.3 `A/src/guidance.rs`: org skills as dynamic Adam skills (231 lines)

`resolve()` (guidance.rs:105-164) calls `guidance.package`, accepting at most 20 items and a 64 KB budget. It registers each item as an `org_{name}` skill whose markdown is prefixed with "cannot expand tools, roles, permissions". The server side is `S/intelligence/guidance/skills.rs`:

- Tables `intelligence_skills` and `intelligence_skill_revisions`, with per-role filtering (`ROLES`, skills.rs:11-19) and pins in `intelligence_guidance_pins` (skills.rs:375).
- Org-authored procedures, revisioned, with source refs.
- This is a second, **org-level** (not project-level) instruction channel.

### 2.4 Skills touching knowledge and lessons

- `A/agent/skills/knowledge-authoring/SKILL.md`:
  - Line 10: the folder taxonomy `decisions/ scopes/ methods/ lessons/ goals/ features/ notes/ briefs/`, the required `type`, a stable `id`, typed links.
  - Line 12: the decision lifecycle and `supersedes`.
  - Line 14: `constrained_by`/`depends_on` bind, while `references` does not.
  - **Line 16 is the entire lesson-capture procedure:** "When a person corrects delivered work, or a verified outcome shows a better way, propose one lesson per correction in `lessons/` with `type: Lesson`, … `applies_to` …, `capture_id` …, `source` …".
- `knowledge-maintenance/SKILL.md` (line 10): "Keep … established domain names precise … Do not create a glossary, contract registry … without a concrete need." This **explicitly discourages** a glossary today, so an ontology plan must revise it.
- `brief-authoring/SKILL.md:8`: "Use established product and domain names."
- Skill wiring:
  - `product-author` loads `knowledge-authoring` (A/agent/subagents/product-author/skills/knowledge-authoring.rs).
  - `knowledge-curator` loads `knowledge-maintenance` but **not** `knowledge-authoring` (A/agent/subagents/knowledge-curator/skills/).
  - The curator's instructions are generic ("Preserve knowledge that helps future work…").

---

## 3. Learning engine: what actually exists

- **Capture.** No server code detects corrections or outcomes. The only "lesson" references outside the codec, validation and selection are the skill text (knowledge-authoring:16) and the delegation prompt string (S/team_work.rs:772). `capture_id` is opaque, chosen by the agent and "reused on retry". `source` is a free-form list of strings, such as an event, thread result or evidence id. Neither field is resolved or verified against any table.
- **Validation** (mod.rs:133-159) requires capture_id, applies_to and source, plus one lesson per capture across the corpus.
  - Consequence: a superseding replacement lesson cannot reuse its predecessor's `capture_id` while the old file remains in the snapshot. Files are never removed once decided, so a replacement needs a new capture_id. The skill does not say this.
- **Acceptance.** This is the same human flow as for decisions (acceptance.rs). Retirement (`action='retire'`, migration 0065) exists primarily for lessons (0065 comment: "for example a lesson").
- **Application "by scope."** `selection.rs:272-302` handles it:
  - An accepted Lesson is method-like. It binds only when one of its `applies_to` keys matches the seed scope's `applies_to` keys or all-token-matches the request text.
  - An accepted Method with no `applies_to` binds all project work.
  - Bound lessons and methods appear in `bind().method` and are rendered into the minion's task as "Methods and lessons (follow each in this work):" (S/team_work.rs:750-786).
- **Outcome signal.** Delivery completion (`S/team_work/completion.rs:26-128`) publishes a `type: Result` OKF file at `results/{thread}/{file}.md`. It carries a `references` link to the scope, validation runs, and the `scope_revision` (completion.rs:68-99), all through `apply_system_tx`. This is the only automatic knowledge write from outcomes. It is evidence, not a lesson.
- **Corrections channel candidates.** These exist as raw material but are not mined:
  - `team_questions` (answers)
  - knowledge decision `rationale` / `decision_note`
  - `intelligence_decisions` (approval replies, S/intelligence/decisions.rs)
  - thread events

### Migrations (tables relevant to knowledge)

The live schema is consolidated in `apps/studio/server/crates/studio-db/migrations/0001_baseline.sql`. Only 0065 touches knowledge afterwards.

| Table | Baseline line | Purpose |
|---|---|---|
| `knowledge_file_heads(project_id PK, revision)` | 1472 | head pointer per project |
| `knowledge_file_publications(project_id, revision PK, parent_revision, actor_id, operation_id UNIQUE/actor, request_sha256, manifest_ref jsonb)` | 1479 | revision DAG and idempotency |
| `knowledge_file_acceptances(id, project_id, thread_id?, file_id, revision, previous_revision, applicability text, actor_id, operation_id, action, result_revision, rationale, superseded jsonb)` | 1494 | human decision receipts |
| `knowledge_file_proposals(thread_id, file_id PK, revision, project_id, applicability)` | 1517 | proposals brought to a thread |
| `knowledge_draft_checkpoints(id, project_id, conversation_id, actor_id, operation_id, request_sha256, base_revision, manifest jsonb, file_count)` | 1528 | per-conversation drafts |
| `workspace_artifacts(document_id PK, thread_id, kind)` | 473 | thread-to-file binding |
| `team_work(… scope_binding jsonb)` / `team_questions` | 1551 / 1572 | delivery binding pins, open questions |
| `intelligence_records(resource_id, title, body, source_resource_id, source_version, supersedes_id, tombstoned_at, search tsvector)` | 682 | legacy record store, now used by memory |
| `intelligence_edges(from_id,to_id,relation,…)` | 699 | legacy typed edges. Only deleted, never inserted, in the current code (S/intelligence/knowledge.rs:239) |
| `intelligence_memory`, `intelligence_goal_evidence` | 713, 727 | private memory; legacy goal evidence |
| `intelligence_context_sources`, `intelligence_skills`, `intelligence_skill_revisions`, `intelligence_guidance_pins` | 1020-1068 | source ceilings, org skills |

`0065_knowledge_retirement.sql` widens `knowledge_file_acceptances_action_check` to `('accept','reject','retire')`, marked `NOT VALID`.

`intelligence_embeddings` (pgvector 1536, HNSW cosine) exists only in `hosted_migrations/0019_semantic_knowledge.sql` and `legacy_migrations/0014`, and only when the `vector` extension is present. The live code merely deletes from it if it exists (S/intelligence/knowledge.rs:249-258). **There is no embedding generation or retrieval anywhere in the current path.**

---

## 4. Knowledge-adjacent subsystems in `S/intelligence/`

All `knowledge.*` capabilities route to `knowledge_files::execute_native` (S/intelligence/mod.rs:937-939). Thread minions are restricted to `knowledge.read|accepted|get` (mod.rs:169-191).

- **knowledge.rs** (263 lines). Despite the name, it is "Shared record guards and receipts for private memory, retained sources and presentation. Team knowledge, goals and their relationships live in OKF files" (knowledge.rs:1-2). It holds:
  - `guard` (policy revision and audience check)
  - `source_visible` (provenance-chain walk over `intelligence_records.source_resource_id`, depth 16)
  - receipt and finish helpers
  - tombstoning `delete`

  It holds no ontology. Its provenance-chain pattern could be reused for "source" verification of lessons.
- **memory.rs** holds actor-private facts (§2.2). It is not team-shared, so it is unsuitable for a customer ontology, which must be project-shared and human-accepted.
- **goals.rs** (41 lines) is a thin adapter. `goals.list` maps to `knowledge.list types=["Goal","Initiative","Measure"]` and `goals.get` to `knowledge.get` with a kind check (goals.rs:10-36). This is **the precedent for a typed view over OKF kinds**; a `concepts.list`/`ontology.*` adapter would look identical.
- **guidance.rs** and **guidance/** (43 lines plus submodules) hold org-authored instruction-only skills (`guidance.put/get/list/package/delete`), automation and connection authorization requests, and `people.list`. These are procedures, not domain facts. They could carry a "how to speak our domain" skill but not the ontology data.
- **sources.rs** and **sources/retained.rs**. `capture()` (sources.rs:42-86) records every resource ID that appears in a tool result into `intelligence_context_sources` (capped at 250 per conversation). That table forms a "source ceiling" used later to bound what skills and automation may cite. It is a provenance ledger, not ontology, but it is a plausible input for "where did this term come from".
- **research.rs** and **research/** cover operator-configured read-only sources from `STUDIO_RESEARCH_SOURCES_JSON`: public base URLs or repository files (research.rs:15-60). Capabilities are `research.list|fetch|read|search`. This is the **only external-ingestion seam today**: customer docs and repos an agent can read. Nothing derives knowledge from them automatically.
- **decisions.rs** and **decisions/** handle human replies and approvals to *invocations* (`intelligence_decisions`, `consume_in_tx` at decisions.rs:16+). This is workflow gating, unrelated to OKF "decision" documents despite the name.
- **organization.rs** contains org, unit and project admin operations (`organization.list/directory/create_*/update_*`, organization.rs:48-51). It is tenant structure, not domain.
- **workspace.rs** (325 lines) covers `workspace.orient/context/create_thread/command/read_document`. `workspace.context` kinds `document`, `document_revisions` and `document_revision` read OKF artifacts through `artifacts::project/list_revisions/get_revision` (workspace.rs:148-206).

**Glossary of system nouns:**

- **Scope:** an OKF file with `type: scope` in `scopes/`. An *accepted* scope is the only thing delivery binds to (context.rs:351). It can be authored, or drafted automatically from a request (request_scope.rs).
- **Feature:** an OKF document in `features/` (a convention only; there is no code constant). It describes a product area or component and links to its constraints with `constrained_by`/`depends_on` (instructions.md table; knowledge-authoring:14). It becomes a selection seed by explicit ID or by BM25 relevance.
- **Brief:** an artifact kind (artifacts.rs:8) and a folder `briefs/`, treated as reference context, "never guidance" (instructions.md table). `frozen_brief` reads it at a recorded revision.
- **Goal:** an OKF `type: Goal|Initiative|Measure` in `goals/` (goals.rs:10).
- **Decision:** an OKF `type: decision`. Accepted decisions are "required guidance".
- **Method:** an OKF `type: method`. It binds all work when it has no `applies_to`.
- **Lesson:** an OKF `type: Lesson` with capture provenance, which binds by `applies_to`.
- **Result:** an OKF `type: Result` written by System on completion.

The domain ontology of a customer is currently none of these. At best it is implicit in `features/` bodies, decision text and `applies_to` keys.

---

## 5. Discovery (Chief) vs Delivery (minion): where domain context enters prompts

**Chief (Discovery/coordination)** is `A/agent/agent.rs`, whose instructions are `A/agent/instructions.md` plus `operating-principles.md` and `native-workflow.md` (A/agent/instructions/*.rs). Domain context reaches Chief in five ways:

1. Static instructions (instructions.md:19-41) teach the on-disk layout, the folder-by-kind table, `system_knowledge_context` first for feature requests, link semantics and frontmatter fields. None of this is customer-specific.
2. Per-turn memory recall (§2.2): private facts, plus knowledge citations that are probably broken today.
3. Dynamic org skills (`guidance.package`, §2.3).
4. Tool results it pulls itself: `system_knowledge_context`, `knowledge_search/get/neighbors`, file reads of `/workspace/knowledge/published` and MAP.md.
5. Subagents: researcher, product-author, architect, planner, delivery-steward, knowledge-curator and signals-investigator (A/agent/subagents/). Each has its own instructions and skill set.

**Delivery minion** is `A/delivery/agent.rs` with `A/delivery/instructions.md`. It has **no memory provider**; there is no `delivery/memory` directory. Its domain context comes from three places:

1. **The delegation message** composed server-side in `S/team_work.rs:750-786`:

   ```
   {message}
   Baseline: knowledge revision R. Deliver scope T (path, file id).
   Required accepted decisions (complete at this revision):
   - title (path, file id; applies by <first why.kind>)
   Methods and lessons (follow each in this work):
   - …
   The published knowledge tree at exactly this revision is on disk read-only at /sandbox/knowledge …
   ```

   The binding is stored in `team_work.scope_binding` (team_work.rs:794).
2. **The whole published tree** at the bound revision, mounted read-only at `/sandbox/knowledge` (`knowledge_bundle::MINION_PATH`, S/team_work/knowledge_bundle.rs:1-21, `tree()` :92, cap 32 MiB). Chief may pin up to 20 extra `references`.
3. Its own `system_knowledge_files action accepted` call (delivery/instructions.md:9-12), which goes through `acceptance::current`.

The minion is told "Chief … owns team alignment, knowledge … and learning; never do that work yourself" (delivery/instructions.md:5-7). The minion therefore cannot propose lessons. The learning loop sits entirely with Chief or product-author after the outcome.

---

## 6. Studio web UI (`apps/studio/web/src`)

- `KnowledgePage.tsx` (127 lines): a library with search (`/knowledge/search?q=`), a standing filter (Accepted guidance, Proposals, Historical, Reference; KnowledgePage.tsx:21, 108-115), and a grid or table showing title, type and status.
- `KnowledgeDocument.tsx` (79 lines): panels for document, activity, people, links and review.
  - The **Links** panel lists outgoing links with their rel, backlinks ("Links here") and unresolved targets (KnowledgeDocument.tsx:63-66).
  - **Review** offers "Use as guidance" (accept) and "Reject proposal" for a proposed document at head, and "Stop using as guidance" (retire) for an accepted one (KnowledgeDocument.tsx:29-30, 75-76).
  - The receipts activity log is at KnowledgeDocument.tsx:61.
- `KnowledgeEditor.tsx` and `useKnowledgeDraft.ts` provide inline editing of reference and proposed documents.
- `knowledge-types.ts`: `Summary` and `DocumentView` types (links, history, receipts).
- In a thread, `TeamWorkSummary.tsx:27-71` shows `knowledgeProposals` (path, revision, "Applies to …", rendered Markdown, accept/reject through the `accept_knowledge` command) and `acceptedKnowledge`. Both come from `S/workspace/projection.rs:291-299`.

There is no graph visualization, no type-specific view (concept, entity, term), and no `applies_to` browser. Humans see documents, standing, links and a binary accept/reject/retire decision.

---

## 7. Existing docs

- `apps/studio/docs/implementation.md:25` is the canonical paragraph. It covers OKF in versioned object storage with Postgres holding heads and receipts only, agents publishing against an exact base and authoring `proposed` only, the Studio REST endpoints, imports stripping approval claims, artifacts linking published files, and "no collaboration provider or Yjs runtime".
- `apps/studio/docs/agent-workflow-protocol.md:41-70` (MCP tools for external agents):
  - Tools: `knowledge_search/list/get/links/context`.
  - The structural required-guidance rules and the five gap codes.
  - The standing definitions.
  - "Knowledge changes … go through the Discovery agent; acceptance is a human decision in Studio."
- `docs/authorization.md:62-105` ("Discovery, delivery and knowledge"): System owns knowledge, completion publishes an attributed OKF result in one transaction, and "A sandbox filesystem is not the team's knowledge store."

---

## Extension seams

### New concept kinds (Entity, Term, Relationship, Rule, Concept)

- **Codec:** `okf::Concept` (okf.rs:61-73) and `okf::parse` (okf.rs:109-179). Add typed fields to the `supabuild` extension, for example `aliases`, `defines`, `domain`, `cardinality` or `examples`. `type` is already free-form, so a new kind needs **no codec change** to be stored, searched and listed.
- **Kind-specific validation:** `mod.rs::validate` → `lessons()` (mod.rs:127-159) is the template. Add a sibling such as `concepts(files)` that enforces required fields and uniqueness of a term or alias across the snapshot, the same way capture_id uniqueness is enforced.
- **Selection semantics:** `okf::is_method_like` (okf.rs:76-78) and the kind checks in `context::prepare` (context.rs:146-152, which excludes decisions and methods from relevance seeding) and `selection::select` (selection.rs:284-301). Decide whether concepts are seeds (as features are today), binding guidance (as decisions are), or always-on context (a new bucket).
- **Typed read adapter:** copy `S/intelligence/goals.rs` (a kind filter over `knowledge.list/get`). Register the capability in `A/src/capabilities.rs` (pattern at :485-495) and in the `S/intelligence/mod.rs` capability lists (:362-386, :415-438).
- **Folder convention and agent guidance:** the `instructions.md` table (A/agent/instructions.md:27-34) and `knowledge-authoring/SKILL.md:10`. `knowledge-maintenance/SKILL.md:10`'s "Do not create a glossary" must change.
- **MAP.md columns:** `materialize()` and `frontmatter()` (A/src/knowledge_files.rs:137-215). Add columns such as aliases or domain, and fix list-valued `applies_to`.
- **Human UI:** `knowledge-types.ts`, plus `KnowledgePage.tsx`'s type and standing filters and `KnowledgeDocument.tsx` panels.
- **Artifact kinds**, if concepts should attach to threads: `artifacts::KINDS` (artifacts.rs:8).

### New relation types (is_a, part_of, has_attribute, synonym_of, instance_of)

- `okf::valid_rel` (okf.rs:181-187) already accepts any `[a-z_-]` rel, so new rels **parse, appear in the graph, and are traversable** through `knowledge.neighbors` (`Graph::traverse` with its `rels` filter, graph.rs:205-249) and appear in UI links today.
- Policy meaning lives only in `selection::BINDING` / `INVERSE_BINDING` (selection.rs:25-27) and `binding_edges()` (selection.rs:155-165). To make ontology edges pull in rules (for example, entity `constrained_by` rule, or `part_of` inheriting a parent's constraints), extend these constants or add a third "inheriting" class handled in the closure loop (selection.rs:215-271).
- The relations legend returned to agents is at `context.rs:230-235`. Update it so agents learn the new semantics.
- Edge resolution is in `Graph::build` (graph.rs:124-142). A non-document target, such as an external IRI, will land in `dangling`. Binding rels turn that into a selection gap (selection.rs:216-224); non-binding rels do not.

### New retrieval signals (aliases/synonyms, concept expansion, embeddings)

- **Tokenizer and index:** `graph::tokens` / `stem` (graph.rs:54-77) and the term weighting in `Graph::build` (graph.rs:95-103). Add alias fields at ×3 like `applies_to`, or perform query-time synonym expansion from accepted Term concepts.
- **Ranking:** `Graph::search` (graph.rs:163-187). A hybrid scorer belongs here. The `graph::cached` key `(project, revision)` (graph.rs:297) is the right cache identity for any derived index, including embeddings computed per revision.
- **Applicability matching:** `selection::key_match` (selection.rs:110-123) and `normalize` (selection.rs:104-106). This is the single function to extend so that `applies_to: "checkout"` also matches the synonyms "basket" or "cart". `acceptance::current`'s exact-equality filter (acceptance.rs:244-247) should be made consistent with it.
- **Relevance gate:** `context.rs` `FLOOR` / `RELATIVE` and seed admission (context.rs:31-32, 127-158).
- **Always-on prompt injection:** `A/src/memory.rs::recall` (memory.rs:24-110). Fix the `items`/`results` mismatch and add an accepted-glossary block for Chief. For the minion, the only prompt seam is the delegation string in `S/team_work.rs:771-786` and the `/sandbox/knowledge` tree (`knowledge_bundle::tree`).
- Legacy pgvector tables exist only behind `hosted_migrations/0019`. Any new embedding store needs a new migration under `studio-db/migrations` (one migration per PR).

### New ingestion sources (docs, repos, schemas, tickets, conversations)

- **Read seam:** `S/intelligence/research.rs` (`Source`, `Location::{Public,Repository}`, research.rs:15-60). Add a `Location` variant for schemas, OpenAPI or ticket exports. Content "never supplies authority" (research.rs:1).
- **Write seam for System-authored proposals:** `knowledge_files::apply_system_tx` (mod.rs:649-742) is how System publishes without an agent working copy; completion.rs:89 and request_scope.rs:95 are the examples. An ingestion job should publish **`proposed`** concept files through it. It must not write `accepted`, because `lifecycle_guard` does not run on this path (see Constraints).
- **Agent-driven path:** Chief or product-author drafts in `/workspace/knowledge/drafts`, then `checkpoint` → `knowledge.publish` (A/src/knowledge_files.rs:755-815). This is the lowest-risk path for an LLM ontology extractor.
- **Correction capture inputs** (none are mined today):
  - `team_questions` answers (context.rs:237)
  - acceptance `rationale` / `decision_note` (acceptance.rs:119-121, 162-165)
  - thread events (`workspace.context thread_events`, workspace.rs:157-185)
  - `Result` files (completion.rs:76-84)

  A capture step could derive `capture_id` deterministically from these IDs, the way `request_scope::Identity::of` does (request_scope.rs:28-37).
- **Provenance verification:** `intelligence::knowledge::source_visible` / `valid_source` (knowledge.rs:96-169) and `sources::capture` (sources.rs:42-86). Use them to check that a lesson's or concept's `source` refers to something the audience may read.

---

## Constraints and invariants we must not break

1. **Files are the only source of truth.** Lifecycle, links and applicability live in frontmatter at an exact revision. Graph, index and standing are derived and rebuildable (okf.rs:1-3, graph.rs:1-2, mod.rs:1-2). Do not add a Postgres table that becomes authoritative for concept or relation state. Receipts only.
2. **Publication is a complete snapshot with compare-and-swap on `expectedRevision`** (an explicit null for the first publication, mod.rs:423-427, 511-515). It is idempotent per `(project, actor, operation_id)` with a request fingerprint (mod.rs:499-510). It is limited to 128 files and 1 MiB (mod.rs:75-79, 105-107; mirrored in agent `merge_files` :913-916). **A large customer ontology will hit 128 files and 1 MiB quickly.** This is a hard design constraint: consider fewer, denser concept files, or raise the limits deliberately in both places.
3. **Agents author only `proposed`.** Decided bytes are immutable through `lifecycle_guard` (mod.rs:163-185). Lifecycle transitions are human-only through `acceptance::decide_tx`, and external grants are refused (acceptance.rs:42-44). The single sanctioned exception is the request-scope auto-accept, which uses the member's own `approve` authority (request_scope.rs:125-145). `apply_system_tx` skips `lifecycle_guard`, so callers must never write non-proposed states through it except from `decide_tx`.
4. **Imports never carry approval.** Studio strips `status` and the `decided_*`, `retired_*` and `superseded_*` fields (studio.rs:79-97).
5. **Decisions are revision-bound.** A human decides an exact reviewed revision, and the decision is refused if the head moved (mod.rs:679-683).
6. **Required guidance is structural and complete or refused.** Lexical relevance may rank, seed and admit unscoped records, but it must never truncate required records. `bind` refuses when `selection.complete` is false (selection.rs:1-5, context.rs:24-26, 378-380). Five gap codes form a public contract (selection.rs:49-57, agent-workflow-protocol.md). Any model-inferred signal such as embeddings must not silently become binding.
7. **Only `constrained_by`, `depends_on` and inverse `constrains` bind. `supersedes` is lifecycle. Everything else is context** (selection.rs:7-13, context.rs:230-235, documented in instructions, skill and MCP docs). Changing this changes delivery behavior for existing corpora.
8. **Lessons** need `capture_id`, `applies_to` and `source`, with one lesson per capture corpus-wide (mod.rs:133-159). Proposed, rejected, superseded and retired lessons never bind. An accepted method without `applies_to` binds all work (selection.rs:15-17, 288-289).
9. **Per-file authorization and audience filtering apply before any derived view.** Graphs, backlinks and search are rebuilt for the caller's visible set (retrieval.rs:68-82). A glossary or always-on injection must go through `graph_at` / `filter_snapshot` and the audience checks, never the shared cache directly.
10. **Thread minions are read-only** for knowledge (A/src/knowledge_files.rs:318-331, S/intelligence/mod.rs:169-191) and deliver against one pinned revision (`scope_binding`, team_work.rs:771-794). Learning stays with Chief.
11. **Stable IDs.** File UUIDs persist across renames. Agent `rescan` keys on frontmatter `id` (A/src/knowledge_files.rs:257-263). Thread artifacts share the file's UUID (artifacts.rs:1-3). Reserved `index.md` and `log.md` paths are not concepts (mod.rs:99-103).
12. **S3 versioning is mandatory and reads are digest-verified** (storage.rs:77-82, 123-127).
13. **One Studio migration per PR** (project memory and the `pre-pr` skill). The live chain is `studio-db/migrations` (0001 baseline … 0076); `hosted_migrations` and `legacy_migrations` are separate migrators (studio-db/src/lib.rs:21-23).
14. **Memory is actor-private and never auto-captured from turns** (A/src/memory.rs:142-143, S/intelligence/memory.rs:1). Shared ontology must not be stored there.
