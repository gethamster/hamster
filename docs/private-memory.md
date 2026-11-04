# Private memory runbook

Contract and rationale: [ADR 0011](adr/0011-private-memory-and-dreaming.md).
Private memory belongs to one person in one organization. Studio owns it; content is
OKF files in the knowledge object store (`memory/{org}/{owner}/…`), and PostgreSQL
holds heads, receipts, deletion controls, evidence and dreaming jobs.

## Surfaces

| Operation | Studio browser API | System MCP tool | Native agent tool |
|---|---|---|---|
| Remember or correct | `memory.remember` | `create memory?key=<key>`; `update memory/<factId>?key=<key>&version=<n>` | `system_memory_remember` |
| Forget exact fact | `memory.forget` | `delete memory/<factId>?key=<key>&version=<n>` | `system_memory_forget` |
| Search / page | `memory.search` | `search memory?q=<words>` | `system_memory_search` |
| Recall within budget | `memory.recall` | `read memory` | automatic each turn and after compaction |
| Dreaming status, turn off/on | `memory.dreaming` (`status`, `disable`, `enable`) | — | — |
| Share or decline a lesson | `memory.lesson_share` | — | — |
| Dreaming snapshot/proposal | — | — | `system_memory_dream_snapshot`, `system_memory_dream_propose` (the run's own conversation only) |

System MCP reaches memory through its path tools (the `memory` section of the System
ontology); the fact is the call's Markdown `body`, and every change takes `?key=`.

Dreaming is a background process and is on for every member. Nobody runs or checks it;
its status, the opt-out and lesson offers are Studio settings for the person, so no
agent conversation or MCP client can read or change them.

Browser calls use `POST /api/v1/intelligence/operations` with
`{"orgId","capability","arguments"}`. Every write takes a stable `operationId`;
retry an uncertain result with the same ID and arguments.

## Operator commands

- `studio memory reindex` rebuilds the recall projection from each owner's head
  manifest, for example after restoring the database. Forgotten facts are absent from
  manifests and stay absent.
- It reads `DATABASE_URL` and the `SYSTEM_KNOWLEDGE_S3_*` configuration and requires
  a migrated schema (`STUDIO_MIGRATE=verify` semantics).

Dreaming runs inside the existing Studio background loop. Defaults: 10-minute lease,
20 evidence items per run, 2 concurrent runs, 3 attempts, 6-hour cadence, 14-day
evidence retention and 200 pending items per owner; a person's first run is one
cadence after their first captured message. `memory.dreaming status` (Studio) reports
these limits, evidence counts by state, overflow, expiry, capture failures, the last
ten runs with errors, and lesson offers. Dispatch uses the organization execution
route of `system-agent`; if it is not configured the run is recorded as `failed` with
the dispatch error and its evidence is retried later.

## Demo sequence

1. As person A in Studio, A's MCP client (`create memory?key=demo-1`), or by telling the
   agent "please remember…":
   `memory.remember`
   `{"operationId":"demo-1","body":"Summarise decisions as tables","origin":"explicit"}`.
   The receipt shows `factId`, `version: 1`, private scope, `attestation` and
   `outcome: created`.
2. Start a fresh projectless private conversation with the agent and ask for a decision summary;
   the turn's recall message cites `memory:{factId}@1` and the answer uses a table.
   Person B, or A in another organization, gets no such fact from `memory.search`.
3. `memory.forget` `{"operationId":"demo-2","factId":…,"expectedVersion":1}`. Search,
   recall and the next fresh turn omit it. `studio memory reindex` does not restore it.
4. Tell the agent in a private conversation "I work from Lisbon on Mondays". The next
   background run consolidates it (in a test stack, set the owner's
   `memory_dream_owners.next_due_at` to now instead of waiting); Studio's status shows it `applied` (or `no_change`/`rejected` with reasons) and recall shows
   the inferred fact with `attestation: dreaming`.
5. A lesson offer appears in Studio's status. From Studio, `memory.lesson_share`
   `{"operationId":"demo-3","offerId":…,"decision":"share","projectId":…}` publishes a
   proposed lesson the team can review; it gains no authority until accepted there.

## Verification

Contract tests (PostgreSQL + S3-compatible store, scripted proposals):

```bash
cd apps/studio/server
TEST_DATABASE_URL=… SYSTEM_KNOWLEDGE_S3_ENDPOINT=… SYSTEM_KNOWLEDGE_S3_BUCKET=… \
SYSTEM_KNOWLEDGE_S3_ACCESS_KEY=… SYSTEM_KNOWLEDGE_S3_SECRET_KEY=… \
  cargo test --locked intelligence::memory -- --include-ignored --test-threads=1
```

They cover receipts and replay, cross-member/issuer/tenant isolation, shared-audience
exclusion, explicit-proof attestation, forget/reindex/remember-again, re-learning
refusal for wording variants and evidence lineage, batch rejection (protected edits,
unsupported claims, injection, quoted text, foreign evidence, forged files), stale
snapshots, lease expiry, crash before commit, concurrent duplicate callbacks, dated
context, budget overflow and paging, and lesson sharing. They do
not prove model quality; a real dreaming run needs a live `system-agent` installation.
