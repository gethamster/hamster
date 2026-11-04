# Product vocabulary: runbook

How Studio learns and serves a project's own names for its concepts (ADR 0012). Terms are
OKF knowledge files (`type: term` in `vocabulary/`); everything here is about how they are
learned, checked, served and undone.

## What people see

- **Knowledge → Vocabulary filter** lists the project's terms. A term's page shows what
  to call it, other names, names never to use, its definition, and its code anchors with
  whether each still exists at the latest scan.
- **Knowledge → Vocabulary changed** (history icon) is the feed: every learned, seeded,
  corrected or undone change, newest first, with who or what made it and how many pieces
  of evidence it rests on. People who can edit knowledge can **Undo** a change, mark a
  term **Not a term**, or **Correct** it. Each writes a suppression, so the same wording
  is not learned again from the same evidence. The panel also says whether learning is
  paused and which names are waiting for shared use.
- **Chief** uses preferred names, asks about ambiguous or new words, and records a
  correction in the same turn ("we call these pitches, not briefs").
- **Delivery** gets a vocabulary block in its delegation, runs `system_terminology_check`
  before completing, and lists names it had to invent as `newTerms` in its result.

## How learning runs

Studio's dreaming loop (one step a second) claims at most one project at a time,
separately from private dreaming's two slots. A project is due when:

| Trigger | When |
| --- | --- |
| Schedule | New evidence and 6 hours since the last run (waits while the project has delivery in progress) |
| Code moved | A new commit was scanned for one of its repositories |
| Bootstrap | Its code was scanned for the first time; areas run one at a time |
| Review | Daily, over up to 10 terms least recently reviewed |

A run leases up to 20 evidence items: shared items, plus at most one author's private
items, and runs in that author's isolated `vocabulary-dream:<project>` conversation. The
agent reads `system_vocabulary_dream_snapshot`, proposes once with
`system_vocabulary_dream_propose`, and Studio verifies the batch (see ADR 0012) and
applies it as accepted by **System vocabulary**, or rejects it with reasons and returns
the evidence to the queue (three attempts).

Every project starts with seed terms Brief, Spec, Plan, Task and Release, applied by the
loop for projects that have none.

## Code inventories

Studio checks each project's code every 5 minutes and scans a commit once:

- GitHub: the project's selected repositories (Settings → Source), at their default
  branch head, through the GitHub App.
- Local: an operator-approved checkout, for stacks without GitHub:

  ```sh
  STUDIO_VOCABULARY_SOURCES_JSON='[{"organizationId":"<org>","projectId":"<project>","repo":"acme/app","root":"/abs/path/to/checkout"}]'
  ```

  `cargo dev` passes this variable from the shell or `.env` to Studio. A local commit is
  the digest of the files read (`tree-<sha256>`).

`POST /api/v1/projects/<project>/vocabulary/inventory` (edit permission) scans now and
learns from what changed; `GET` lists the newest scan of each repository.

## Operating

| Need | Do |
| --- | --- |
| Status | `GET /api/v1/projects/<project>/vocabulary` (or `vocabulary.status` from Chief): schedule, evidence by state, last runs and reasons, held names, inventories, 30-day changes, undos and corrections |
| Pause learning for a project | `PATCH /api/v1/projects/<project>/vocabulary/settings` `{"paused":true}` (approve permission). Capture continues; nothing is claimed |
| Stop capturing messages | `{"capture":false}`; existing evidence still expires |
| Drive a run now (test stacks) | `UPDATE vocabulary_settings SET next_due_at=now() WHERE project_id='<project>'` |
| Undo, Not a term, Correct | The feed, or `POST …/vocabulary/changes/<id>/undo`, `POST …/vocabulary/terms/<id>/not-a-term`, `POST …/vocabulary/terms/<id>/correct` with `{preferred, aliases, avoid:[{name,reason}], definition}` |

Evidence is kept 30 days unprocessed, at most 500 pending per project; excerpts are
cleared when settled. Forgetting a private memory (ADR 0011) does not delete a term that
shared evidence still supports; a term resting only on withdrawn private evidence is
retired by the next review.
