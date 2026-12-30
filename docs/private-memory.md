# Private memory runbook

Contract and rationale: [ADR 0011](adr/0011-private-memory-and-dreaming.md).
Private memory belongs to one person in one organization. Studio owns it; content is
OKF files in the knowledge object store (`memory/{org}/{owner}/…`), and PostgreSQL
holds heads, receipts, deletion controls, evidence and dreaming jobs.

## Surfaces

| Operation | Studio browser API | System MCP tool | Native agent tool |
|---|---|---|---|
| Remember or correct | `memory.remember` | `create memory?key=<key>`; `update memory/<factId>?key=<key>&version=<n>` | `memory_remember` |
| Forget exact fact | `memory.forget` | `update memory/<factId>/removal?key=<key>&version=<n>` | `memory_forget` |
| Search / page | `memory.search` | `search memory?q=<words>` | `memory_search` |
| Recall within budget | `memory.recall` | `read memory` | automatic each turn and after compaction |
| Dreaming status, turn off/on | `memory.dreaming` (`status`, `disable`, `enable`) | — | — |
| Share or decline a lesson | `memory.lesson_share` | — | — |
| Dreaming snapshot/proposal | — | — | `memory_dream_snapshot`, `memory_dream_propose` (the run's own conversation only) |

System MCP reaches memory through its path tools (the `memory` section of the System
ontology); the fact is the call's Markdown `body`, and every change takes `?key=`.

Dreaming is a background process and is on for every member. Nobody runs or checks it;
its status, the opt-out and lesson offers are Studio settings for the person, so no
agent conversation or MCP client can read or change them.

Browser calls use `POST /api/v1/intelligence/operations` with
`{"orgId","capability","arguments"}`. Every write takes a stable `operationId`;
retry an uncertain result with the same ID and arguments.

## AWS object storage

An AWS installation configures `SYSTEM_KNOWLEDGE_S3_BUCKET` and
`SYSTEM_KNOWLEDGE_S3_REGION` (or `AWS_REGION`). The endpoint defaults to the
regional S3 endpoint; `SYSTEM_KNOWLEDGE_S3_ENDPOINT` remains available for a
compatible store. Enable bucket versioning: published references pin exact
versions, and a bucket returning no version ID is refused.

Leave `SYSTEM_KNOWLEDGE_S3_ACCESS_KEY` and `SYSTEM_KNOWLEDGE_S3_SECRET_KEY`
unset for EKS Pod Identity, web identity, or the instance role. The storage client
refreshes these credentials and uses the same provider for permanent version
deletion. Explicit temporary credentials additionally require
`SYSTEM_KNOWLEDGE_S3_SESSION_TOKEN`. Give only Studio's role access to its own
bucket, including version reads and deletion; sandbox workloads receive no
storage credentials.

## A workspace restored from another installation

The tenant manager copies every stored version into the new bucket, with its old version
number and SHA-256 next to it, and gives Studio two settings. No other workspace has them.

| Setting | Meaning |
|---|---|
| `SYSTEM_KNOWLEDGE_S3_RESTORED_FROM` | The earlier store, `<endpoint>/<bucket>`, as the restored references name it. |
| `STUDIO_RESTORED_AT` | When the import started, in milliseconds since 1970. |

**Stored files.** References to the earlier store stay as they are. Studio finds each
copy by key, old version number and SHA-256. If none or several match, only that file
fails, with one log line. References to any other store fail as they always did. New
versions are written as usual. Deleting media removes only its own copy, and only when
nothing else names it. Many copies are older versions of their key: never remove old
versions as unused, and never add a lifecycle rule for them.

`studio storage check` reads every reference and counts for each kind of file how many
copies are found, missing or not unique. It also counts, for each kind of row sealed with
the service secret, how many open, are lost, have expired, or none of these (`other`). It
changes nothing, and fails if a copy is missing or not unique, or if a message, a webhook, an
alert destination or a pending sign-in is `other`. Slack subscriptions are counted too, but
never fail the check: they work without their secret. Only a sign-in can be `expired`, and
then nobody can use it. Run the check with both settings in its environment before Studio
gets them.

**Rows sealed with a service secret that no longer exists.** `STUDIO_HARNESS_SERVICE_SECRET`
seals webhook subscriptions, messages between members, alert destinations and pending
sign-ins. A row that does not open never stops the others. Studio treats it as lost only
if it was last sealed before `STUDIO_RESTORED_AT`, and the first row sealed since then opens.
That row shows that the secret is the restored workspace's own, and not a wrong setting:

- A webhook gets no more events, and Settings asks the member to set it up again.
- A message keeps its sender and date, and says that its text could not be restored.
- An alert destination stays in the list and works again once its owner saves it.

Slack notifications and the Slack thread list need no secret and go on. For every other row
that does not open, Studio logs one error and changes nothing. If nothing was sealed since
the restore, no row is lost yet: one message to a teammate is enough.

## Operator commands

- `studio memory reindex` rebuilds the recall projection from each owner's head
  manifest, for example after restoring the database. Forgotten facts are absent from
  manifests and stay absent.
- It reads `DATABASE_URL` and the `SYSTEM_KNOWLEDGE_S3_*` configuration and requires
  a migrated schema (`STUDIO_MIGRATE=verify` semantics).

Dreaming runs inside the existing Studio background loop. Defaults: 10-minute lease,
20 evidence items per run, 2 concurrent runs, 3 attempts, 6-hour cadence, 14-day
evidence retention and 200 pending items per owner. A run takes only as many items as it can
read whole (about 14 of the longest), and its snapshot always reaches the model whole: a
person with many facts has those that share words with the texts in it in full and the others
by title, which a second read with `facts` gives in full. An answer counts only after the run
got its snapshot, so no item is settled that the agent did not get. A sentence worded too
freely for the item it cites is left out alone: the rest is stored, its item waits for a later
run, and the log and the run's `leftOut` say how many and why, without the text. Any other
refusal still rejects the whole answer. A person's first run is one
cadence after their first captured message. `memory.dreaming status` (Studio) reports
these limits, evidence counts by state, overflow, expiry, capture failures, the last
ten runs with errors, and lesson offers. Dispatch uses the organization execution
route of `system-agent`; if it is not configured the run is recorded as `failed` with
the dispatch error and its evidence is retried later.

Only a run the model answered counts as an attempt. After three runs in all, evidence that
runs without an answer used up is set aside: its text is kept, no run starts for it, and the
status counts it as `setAside`. The next answered run gives it back to the queue. At most 200
items per owner are set aside; beyond that the oldest are dropped, counted as
`droppedOverflow` and logged.

## Demo sequence

1. As person A in Studio, A's MCP client (`create memory?key=demo-1`), or by telling the
   agent "please remember…":
   `memory.remember`
   `{"operationId":"demo-1","body":"Summarise decisions as tables","origin":"explicit"}`.
   The receipt shows `factId`, `version: 1`, private scope, `attestation` and
   `outcome: created`.
2. Start a new Chief session (in any of A's projects) and ask for a decision summary;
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
