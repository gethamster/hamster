# 06 — Rust port: modules, types, seams

This is a port of *patterns*, not of code. Upstream is Python, SQLAlchemy and LangChain, and none
of it is linked or vendored. Below are the modules that change, the new modules, and type
sketches, written to the [rust-best-practices](../../../.agents/skills/rust-best-practices/SKILL.md)
conventions:

- enums instead of strings for closed sets;
- `Result` with typed errors at boundaries;
- no stringly-typed lifecycle.

Paths: `S/` = `apps/studio/server/src/`, `A/` = `apps/agent/`.

## 1. Map of changes

| Location | Change | New / changed |
| --- | --- | --- |
| `packages/product-inventory/` (new crate, path dependency like `packages/provider-library`) | A pure, deterministic scanner over a `Tree` trait. Produces `Inventory` | new |
| `S/knowledge_files/okf.rs` | `Link.cardinality: Option<Cardinality>`; `Concept.term: Option<TermSpec>` parsed from `supabuild.term` | changed |
| `S/knowledge_files/vocabulary.rs` | `TermIndex` (phrase → term IDs), phrase matching, `resolve(phrases) -> Coverage` | new |
| `S/knowledge_files/graph.rs` | Build a `TermIndex` with the graph; weight aliases ×3 in BM25 | changed |
| `S/knowledge_files/mod.rs` | `validate` → `terms(files)` (sibling of `lessons`); raise the file and byte limits (PR 1) | changed |
| `S/knowledge_files/selection.rs` | `Selection.vocabulary`; alias-expanded `key_match`; term seeds | changed |
| `S/knowledge_files/context.rs` | `terms` input; `vocabulary` output; pin terms in `bind()`; relations legend | changed |
| `S/knowledge_files/acceptance.rs` | `current()` uses the normalized key matching from selection | changed (small) |
| `S/vocabulary/` (new module) | `inventory.rs` (fetch and scan at a commit, store the artifact), `evidence.rs`, `compile.rs` (tick, claim, dispatch, snapshot, propose), `verify.rs`, `suppress.rs`, `status.rs`, `glossary.rs`, `terminology.rs` | new |
| `S/intelligence/mod.rs` | Register the capabilities `vocabulary.glossary`, `vocabulary.terms`, `vocabulary.term`, `vocabulary.coverage`, `vocabulary.dream_snapshot`, `vocabulary.dream_propose`, `vocabulary.status`, `terminology.check` | changed |
| `S/integrations/conversations.rs` | `send_scoped`: project-audience evidence capture beside the memory capture call | changed |
| `S/main.rs` | A dedicated `tokio::spawn` loop for the compile `tick`, as dreaming has | changed |
| `S/system_mcp/tools.rs` | Read-only `vocabulary_terms`, `vocabulary_term`, `vocabulary_coverage` for external MCP clients, beside the existing `knowledge_*` tools | changed |
| `S/team_work.rs` | Vocabulary block in the delegation message | changed |
| `S/team_work/completion.rs` | Carry `terminology` and `new_terms` into the Result frontmatter | changed |
| `S/github/` | Fetch a repo archive at a commit with the installation token (needed by `inventory.rs`) | changed [I: no archive fetch exists today] |
| `studio-db/migrations/` | Exactly one migration for the PR (see [07](07-plan-of-attack.md)) | new |
| `A/src/capabilities.rs` | Agent tools `vocabulary_terms`, `vocabulary_term`, `vocabulary_coverage`, plus run-only `vocabulary_dream_snapshot` and `vocabulary_dream_propose` | changed |
| `A/src/memory.rs` (on the memory branch) | Replace the knowledge-recall half with an `vocabulary.glossary` call | changed |
| `A/src/knowledge_files.rs` | Checkpoint sends changed files plus the base revision; MAP.md gets a vocabulary section and handles list-valued frontmatter | changed |
| `A/agent/skills/product-vocabulary/` | New runtime skill | new |
| `A/agent/skills/knowledge-maintenance`, `brief-authoring`, `knowledge-authoring`; `A/agent/instructions.md` folder table; `A/delivery/instructions.md` | Guidance updates | changed |
| `A/agent/subagents/knowledge-curator/skills/` | Load `product-vocabulary` and `knowledge-authoring` | changed |
| `apps/studio/web/src/` | Vocabulary filter, Anchors panel, compile review grouping | changed |

## 2. Core types

### 2.1 OKF term spec (`okf.rs`)

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cardinality { One, Many }

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub rel: String,
    pub target: String,
    /// Only meaningful on `has`; ignored by older readers.
    pub cardinality: Option<Cardinality>,
}

#[derive(Clone, Debug)]
pub struct Avoid { pub name: String, pub reason: String }

/// `supabuild.term`. Present only on `type: term` documents.
#[derive(Clone, Debug)]
pub struct TermSpec {
    pub preferred: String,
    pub aliases: Vec<String>,
    pub avoid: Vec<Avoid>,
    pub definition: String,
    pub identity: Option<String>,
    pub states: Vec<String>,
    /// Inventory anchors as written; parsed on use, never trusted as resolved.
    pub represents: Vec<String>,
}

pub fn is_term(kind: &str) -> bool { kind.eq_ignore_ascii_case("term") }
```

`parse` keeps accepting any document. A malformed `supabuild.term` only becomes an error inside
`validate`, which preserves today's "store anything with a `type`" behaviour for other kinds.

### 2.2 Phrase normalization and the term index (`vocabulary.rs`)

```rust
/// Normalized phrase: lowercase tokens from `graph::tokens` (stemmed), joined by one space.
/// "Release Cohorts" and "release-cohort" normalize alike.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Phrase(String);

impl Phrase {
    pub fn of(text: &str) -> Option<Self> { /* graph::tokens → join; None if empty */ }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Via { Preferred, Alias, Avoided }

pub struct TermIndex {
    by_phrase: BTreeMap<Phrase, Vec<(Uuid, Via)>>,
    /// Longest phrase length in tokens; bounds the sliding window in `scan`.
    max_len: usize,
}

impl TermIndex {
    /// Built from the caller-visible graph only (inherits `graph_at` filtering).
    pub fn build(graph: &Graph) -> Self { /* accepted + proposed terms; historical skipped */ }
    /// Whole-phrase occurrences in free text, longest match first, non-overlapping.
    pub fn scan(&self, text: &str) -> Vec<Hit> { … }
    /// Deterministic coverage for the phrases Chief extracted.
    pub fn resolve(&self, graph: &Graph, phrases: &[String]) -> Coverage { … }
}

pub struct Coverage {
    pub matched: Vec<Matched>,
    pub avoided: Vec<Matched>,
    pub ambiguous: Vec<(String, Vec<Uuid>)>,
    pub proposed: Vec<Matched>,
    pub uncovered: Vec<String>,
}
impl Coverage { pub fn ratio(&self) -> f64 { … } }
```

### 2.3 Inventory (`packages/product-inventory`)

```rust
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "locator", rename_all = "snake_case")]
pub enum Anchor {
    Code { path: String, symbol: Option<String> },
    Pkg(String),
    Route { method: Method, path: String },
    Table { table: String, column: Option<String> },
    Flag(String),
    Env(String),
    Cli(String),
    Ui(String),
    Doc { path: String, heading: Option<String> },
}

impl FromStr for Anchor { /* "route:POST /api/x", "table:t.c", "code:p#S" */ }

pub trait Tree {
    fn files(&self) -> Box<dyn Iterator<Item = &str> + '_>;
    fn read(&self, path: &str) -> Option<&[u8]>;
}

pub trait Scanner: Send + Sync {
    fn name(&self) -> &'static str;
    fn scan(&self, tree: &dyn Tree, out: &mut InventoryBuilder);
}

#[derive(Serialize, Deserialize)]
pub struct Inventory {
    pub schema_version: u32,
    pub repo: String,
    pub commit: String,
    pub anchors: BTreeSet<Anchor>,
    /// Split identifier phrases → frequency; the product's own words.
    pub identifiers: BTreeMap<String, u32>,
    /// Scanners that could not finish; a partial inventory says so (fail closed upstream-style).
    pub incomplete: Vec<String>,
}

pub fn scan(tree: &dyn Tree, scanners: &[&dyn Scanner]) -> Inventory { … }
```

v1 scanners: `cargo`, `npm`, `rust_pub_items`, `ts_exports`, `axum_routes`, `next_routes`,
`openapi`, `sql_migrations`, `env`, `clap`, `markdown_headings`. Each one is a small regex-level
module with fixture tests. Tree-sitter can replace individual scanners later without changing
`Inventory`.

**Trust boundary.** Studio computes the inventory itself, from a GitHub archive fetched with the
project's installation token. **It never accepts one submitted by an agent sandbox**, because the
inventory acts as the verifier's veto (05 §4, check 6) and must not be forgeable by the agent it
checks. It is stored as a digest-verified object at `projects/{p}/inventory/{repo}/{commit}.json`,
with a receipt row.

### 2.4 Compile proposal and verifier (`S/vocabulary/compile.rs`, `verify.rs`)

```rust
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    CreateTerm { term: TermDraft, evidence: Vec<Uuid> },
    ReviseTerm { target: Uuid, expected_sha: String, patch: TermPatch, evidence: Vec<Uuid> },
    DeclareAmbiguity { terms: [Uuid; 2], phrase: String, evidence: Vec<Uuid> },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Proposal {
    pub run_id: Uuid,
    #[serde(default)] pub operations: Vec<Operation>,
    pub no_change: Option<NoChange>,
}

/// Closed outcome set: there is no generic "ok".
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome { Applied, NoChange, Rejected, Stale, Failed }

pub enum Refusal {
    Bounds, UncitedOrForeignEvidence { at: String }, NameNotInEvidence { at: String, name: String },
    UnsupportedDefinition { at: String, support: f32 }, AnchorUnresolved { at: String, anchor: String },
    AnchorNotCandidate { at: String, anchor: String }, UndeclaredCollision { at: String, phrase: String },
    Suppressed { at: String }, AuthorityClaim { at: String }, InstructionShaped { at: String },
    StaleTarget { at: String }, Stale,
}

pub fn verify(ctx: &RunContext, proposal: &Proposal) -> Result<Verified, Vec<Refusal>>;
```

`verify` is pure. `RunContext` holds the leased evidence, the term index, the inventory, the
candidate anchors and the suppressions, so the whole verifier is unit-testable without Postgres
or S3. The text-support helpers should be **lifted from `intelligence/memory/document.rs`**
(memory branch, `:157-312`) into a shared `S/evidence_support.rs` rather than copied:

- `normalize`, `digest`, `words`, `containment`;
- `support` and `SUPPORTED`;
- `trusted_text`, `instruction_like`, `bounded`;
- `word_hashes`, generalized from an owner salt to a `Salt` (owner or project).

`memory::document` then re-exports them, so its existing tests prove the move preserves behaviour.
That move belongs in the first PR after the memory branch merges.

### 2.5 Selection additions (`selection.rs`)

```rust
pub const VOCABULARY_CAP: usize = 32;

#[derive(Default)]
pub struct Selection {
    // … existing fields unchanged …
    /// Accepted terms that apply, with reasons. Supporting context; never a Gap.
    pub vocabulary: Vec<(Uuid, Vec<Value>)>,
    pub vocabulary_truncated: usize,
}

/// `key_match`, extended: request phrases that hit an accepted term contribute that term's
/// `applies_to` keys, with `matched: "alias"` and the term ID in the reason.
fn key_match(keys: &[String], work: &WorkKeys) -> Option<Value>;

pub struct WorkKeys {
    pub seed_keys: BTreeSet<String>,
    pub request_terms: BTreeSet<String>,
    /// key → term that contributed it through an alias hit.
    pub alias_keys: BTreeMap<String, Uuid>,
}
```

Everything else in the binding closure stays as it is. `BINDING` and `INVERSE_BINDING` are not
extended in v1. Constraint inheritance through `part_of` is decision D4.

## 3. Migration: exactly one

On `main` at `b907750e` the chain ends at `0080_workspace_attachments.sql` (`0079` is private
memory). The PR adds one file, `0081_product_vocabulary.sql`. Recheck the number if main gains a
migration before it merges. It contains:

| Table | Purpose |
| --- | --- |
| `vocabulary_inventories(project_id, repo, commit, object_ref jsonb, scanned_at, incomplete text[])` | A receipt pointing at the derived inventory artifact, never content |
| `vocabulary_settings(project_id, paused bool, capture bool, updated_by, updated_at)` | The operator pause and the capture off switch. Learning is on by default |
| `vocabulary_evidence`, `vocabulary_suppressions` | Project-keyed evidence and suppressions, mirroring `memory_evidence` and `memory_suppressions` |
| `memory_dream_runs` gains `subject_kind` (`owner` \| `project`) and a nullable `project_id`; `memory_dream_owners` gets a project sibling for cadence | One shared run engine (08 §5) |
| A System principal for automatic acceptance receipts | `decided_by: system:vocabulary` (08 §2) |
| Data rewrite (no new table) | `UPDATE workspace_artifacts SET kind='document' WHERE kind IN ('brief','criteria','plan')`, retiring those artifact types (07 C1) |

Terms are files. The term index and usage counts are derived and held in memory per
`(project, revision)`.

## 4. Testing approach

Proportionate, per the repo's verified-delivery guidance:

- **Pure unit tests** for:
  - the codec (term parse, cardinality);
  - `Phrase` and `TermIndex` (stemming, longest match, overlaps);
  - `key_match` alias expansion;
  - every verifier refusal, one test each, mirroring `memory/tests.rs`;
  - each inventory scanner against small fixtures;
  - the usage-ordering test (05 §7).
- **Contract tests** (Postgres plus S3, `--include-ignored`, as for memory): the compile run
  state machine (claim, stale, duplicate callback, lease expiry, crash before commit) and
  suppression after a rejection.
- **Selection regression**: today's selection tests must pass unchanged for corpora without
  terms. This proves v1 changes nothing for existing projects.
- **Runtime evals** (`apps/agent/evals/`): trap-style cases for `product-vocabulary`; see
  [07 §3](07-plan-of-attack.md#3-evals-trap-style).
