# ADR 0011: Private memory files, forgetting and dreaming

Status: accepted for implementation, 2 November 2026. Continues the Supabuild ADR
sequence (0009 unified identity and agent runtime; 0010 reliable context and the
first learning loop), which lives in the Supabuild workspace. It resolves the
private-memory follow-up that ADR 0010 left open. Source base:
`oss-system` main `48379f510eeb8bddd884a13f9980b8a8e46c9bf4`.

## Context

Before this change, `apps/studio/server/src/intelligence/memory.rs` stored private
facts as `intelligence_records` + `intelligence_memory` rows keyed by
`(org, owner, key)`, with `explicit`/`inferred` origin, source-message verification
for explicit writes in conversations, receipts in `commands`, and a tombstone that
made a forgotten key unusable. `apps/agent/src/memory.rs` recalled up to 20 rows per
fresh turn and after compaction through Adam's `MemoryProvider`. There was no
evidence capture, consolidation, MCP access or way to deliberately restore a
forgotten fact. Callers: the native capability catalog and specialist/automation
filters (`intelligence/mod.rs`), Studio's browser operation endpoint, the agent's
`system_memory_*` tools and recall provider, and the broker/routine smokes.

## Inherited decisions (unchanged)

- A principal is the exact `(issuer, subject)` pair, resolved to one `users.id`
  (ADR 0009). Memory ownership is `(organization, that user)`. Agent and service
  identities are provenance and delegated authority, never owners.
- Private, team-decision and method-lesson knowledge stay separate (ADR 0010). A
  proposal never self-authorizes; acceptance and mandatory binding belong to the
  team knowledge workflow.
- Markdown/OKF files in versioned object storage are the content model; PostgreSQL
  holds heads, receipts and controls (ADR 0007/0008).
- Explicit facts are protected from inferred change; a model-supplied origin is not
  proof; receipts make retries idempotent (existing `memory.rs` contract).
- Adam's `MemoryProvider` is the recall seam; `system-agent`, Adam and OpenShell are
  the only agent runtime.

## Decisions made here

**Storage.** Each fact is one OKF file (`type: memory-fact`) at
`memory/{org}/{owner}/facts/{factId}`; a per-revision manifest lists the owner's
active facts. Frontmatter carries schema, stable fact ID, version, organization,
owner, origin (`explicit` | `inferred` | `migrated`), protection, attestation,
evidence references, supersession, timestamps and optional `valid_until`. System
renders every published byte. A content hash is a dedupe key, not identity.

**Atomic visibility.** A mutation locks `memory_heads(org, owner)`, uploads new fact
objects and a manifest, then in the same PostgreSQL transaction inserts the
`memory_publications` receipt, moves the head and refreshes `memory_fact_index`.
Object uploads before commit are unreferenced if the process dies; nothing becomes
visible. This reuses the knowledge-file publication pattern. Every mutation path
(explicit commands, dreaming apply, migration) serializes on the same row lock.

**Derived index, not a second store.** `memory_fact_index` holds IDs, versions,
protection, a digest, the object reference, title and a `tsvector` for recall. It is
rebuilt from the head manifest (`studio memory reindex`) and is never read as the
authority for content. Forgetting deletes the row.

**Explicit commands.** `memory.remember`, `memory.forget`, `memory.recall` and
`memory.search` are deterministic and need no model. Receipts name `factId`,
`version`, `revision`, `scope`, origin, protection, attestation and `outcome`
(`created`, `updated`, `confirmed`, `unchanged`, `restored`, `forgotten`).
Attestation is set by System from the channel: `browser` (Studio session),
`human_message` (verified human-sourced message containing the fact, as before),
`delegated_client` (the person's own System MCP client under their live grant),
`agent_source`, `dreaming` or `migration`. Correction targets a `factId` at an
`expectedVersion`; forget targets an exact `factId` and version, never a fuzzy match.

**Scope.** Every operation requires an audience of exactly the owner. A shared
audience gets `excluded: shared_audience` and no count; writes are refused. Another
member, a same-named principal from another issuer, or the same person in another
organization resolves to a different scope. Membership and policy revision are
rechecked inside each operation's transaction.

**Forgetting.** Forget removes the fact from the head (recall, search, new context)
and records a `memory_suppressions` row holding the normalized digest, owner-salted
word hashes and the fact's evidence references, never its words. Earlier receipts
lose their request content; cited evidence excerpts are cleared and unprocessed ones
withdrawn. Suppressions persist across restarts and index rebuilds and are checked
under the head lock by every automated path. Only an explicit remember from the
person restores a suppressed fact, under a new operation and a new fact ID.

Supported matching guarantee: automated creation is refused when it (1) has the same
normalized wording, (2) contains at least 75% of the significant words of the
forgotten fact (spelling/stem-insensitive), or (3) cites evidence the forgotten fact
was learned from. A synonym rewrite supported only by new, independent evidence is
not caught; that is new learning, not semantic erasure. Forget is removal from active
use and suppression of automatic re-learning. It does not physically delete retained
object versions, backups or transcripts, and cannot retract bytes already delivered
to a client; a conversation that already showed the fact keeps it in its history,
while every later turn's recall omits it.

**Privacy boundary for agents.** No private memory directory is mounted into any
sandbox, including the shared Discovery workspace. The agent sees private facts only
as recall messages or `memory.dream_snapshot` results returned to a session whose
verified audience is the owner alone. A per-owner isolated filesystem view is not
built in this iteration; anything that would materialize private files must first add
that isolated execution scope. Agents may submit candidate fact files, from which
System takes only title, body and `valid_until`; origin, identity, owner, protection,
evidence or status claims are refused.

**Evidence.** With the person's consent (`memory.dreaming enable`, from Studio or
their MCP client, never an agent turn), Studio records their human-sourced messages
in their own private, projectless conversations as `memory_evidence`: stable ID,
conversation and source operation, 2,000-character excerpt, digest, capture time and
14-day expiry. System-sourced, forwarded, external-agent and shared-audience messages
are never captured. At most 200 pending items per owner; overflow, expiry and capture
failures are counted and reported by `memory.dreaming status`. Excerpts are cleared
once settled, expired, revoked or forgotten. Disabling discards unprocessed evidence.
Explicit remember and forget behave identically either way.

**Dreaming.** Studio's existing background loop calls `dreaming::tick`: expire
leases and evidence, then claim at most one owner (manual requests first, then the
most overdue; one active run per owner; two runs installation-wide) with up to 20
pending items, leased for 10 minutes against the exact head revision and suppression
sequence. Dispatch sends a System-sourced instruction message to the owner's private
`memory-dream` conversation on the organization execution route of `system-agent`;
the agent calls `memory.dream_snapshot` and then `memory.dream_propose` once. Rust
verifies the whole batch: run, lease and calling conversation; current membership;
unchanged revision and suppressions (otherwise `stale`: evidence returns to the queue
and the owner is re-scheduled); bounds; each change citing this run's own readable
evidence; lexical support of at least 50% of the fact's significant words in the
cited, unquoted evidence; no instruction-shaped content; no protected target; no
suppressed or duplicate wording. Any invalid item rejects all of them. Apply,
evidence settlement and the run outcome commit in one transaction with publication
operation `dream:{run}`; duplicate callbacks replay the stored outcome, a different
proposal for a settled run conflicts, and an expired or superseded run cannot commit.
`no_change` settles evidence only after the same snapshot check; `rejected` releases
it with an attempt count (three attempts, then `failed`). Inference is not
exactly-once; effects are idempotent.

**Lessons.** A proposal may include up to three supported lessons. They become
private `memory_lesson_offers`, deduplicated per owner; a declined or shared lesson
is not offered again. Only the owner (Studio or their MCP client) can share one into
a project they can edit. Sharing publishes a `type: lesson`, `supabuild.status:
proposed` OKF file through the existing knowledge publication path, without the
private evidence (its `capture_id` and `source` are the opaque offer reference, so one
offer yields one lesson, and it keeps the `applies_to` dreaming had to name), or links the existing document with the same wording. It carries
no acceptance, binding or permission.

**Migration.** Migration `0072_private_memory_files` adds the control tables. Each
owner's legacy rows migrate once under the head lock, on first memory use or with
`studio memory migrate`: live rows keep their resource ID as fact ID, owner, key as
title, source as evidence, and explicit protection (`origin: migrated`,
`protected: true`); tombstoned rows become suppressions keyed by the former key's
digest. After migration the legacy rows are never read. The legacy write path is
removed; dropping `intelligence_memory` and its records is a later contract
migration once every installation has migrated.

## Consequences and limits

- A project Discovery conversation's audience is every reader of the project, so it
  receives no private facts; private recall applies in the person's own projectless
  conversations, their MCP client and Studio. This is unchanged from main. Bringing a
  person's memory into a shared project session needs an explicit per-turn,
  owner-only delivery design, not a wider audience.
- Recall is lexical PostgreSQL full-text search over the derived index, with a
  12,000-character budget, deterministic order (protected, relevance, current before
  past-dated, newest, ID) and `total`, `complete`, `nextOffset`. Agents are told when a
  page is partial. Embeddings are not a prerequisite.
- Support and paraphrase checks are deterministic lexical heuristics. A model verifier
  may be added for semantic support; it cannot replace these checks.
- Unreferenced object versions from crashed publications are not yet garbage-collected.
- Evidence comes only from private conversation messages; Delivery results and team
  threads are shared material and are not private evidence.
- Recovery, graph traversal, complete accepted-guidance binding and the team
  acceptance journey stay with the reliable-journey work. This change only reaches
  its proposal seam (`knowledge_files::apply_system_tx`).
