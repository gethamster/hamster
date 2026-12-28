# Product vocabulary: runbook

How Studio learns and serves a project's own names for its concepts (ADR 0012). Terms are
OKF knowledge files (`type: term` in `vocabulary/`); everything here is about how they are
learned, checked, served and undone.

## What people see

- **Knowledge → Vocabulary filter** lists the project's terms. A term's page shows what
  to call it, other names, names never to use, its definition, what it is a kind of or part
  of (or the same as in another project), how to write about it, and its code anchors with
  whether each still exists at the latest scan.
- **Relations** (`supabuild.term.relations`: `kind_of`, `part_of` a term of this project,
  `same_as_in` a term of another project of the organization) are context, never rules: they
  are not OKF links, so selection, closure and delivery binding never follow them. At most 10
  per term, never a loop.
- **Instruction** (`supabuild.term.instruction`, at most 300 characters): how to write about
  the concept, shown as "When writing about it". Only a person writes it (Correct, or Chief
  when their latest message states it); learning never does.
- **Knowledge → Vocabulary changed** (history icon) is the feed: every learned, seeded,
  corrected or undone change, newest first, with who or what made it and how many pieces
  of evidence it rests on. People who can edit knowledge can **Undo** a change, mark a
  term **Not a term**, or **Correct** it. Each writes a suppression, so the same wording
  is not learned again from the same evidence. The panel also says whether learning is
  paused and which names are waiting for shared use.
- **Evidence** is a person's own messages to Chief, typed in Studio or a chat bot or sent
  by their own agent over MCP (shared in a thread, private in their own Chief chat), code
  changes, names delivery reported, and the team's shared record: thread comments, thread
  titles and briefs, change titles and descriptions, and published documents. Each item
  records who wrote it: a person (their messages and comments, and documents they accepted
  themselves in Studio or on a card), an agent (thread titles and briefs, unaccepted
  documents, change descriptions, delivery sandbox comments and reports), or the code.
- **Chief** uses preferred names, asks about ambiguous or new words, and records a
  correction in the same turn ("we call these pitches, not briefs").
- **Delivery** gets a vocabulary block in its delegation (counted inside the start limit:
  instructions go first, then relations, then the last terms), runs `terminology_check`
  before completing, and lists names the vocabulary lacks as `newTerms` in its result,
  whether it made them up or took them from neighbouring code.

## How learning runs

Studio's dreaming loop (one step a second) claims at most one project at a time,
separately from private dreaming's two slots. A project is due when:

| Trigger | When |
| --- | --- |
| Schedule | New evidence and 6 hours since the last run, also while delivery is in progress (each delivery keeps the vocabulary it started with) |
| Code moved | Its new commits are read together, at the project's next scheduled run once the oldest has waited for 24 hours or 20 of them wait |
| Bootstrap | Its code was scanned for the first time; areas run one at a time |
| Review | Daily, over up to 10 terms least recently reviewed. With new text waiting, the run reads both |

A review with no new text starts no run and asks no model. Studio itself drops a code place
that two scans did not find, retires a term that names no code place and was not used for 90
days or rests only on withdrawn text, and marks the terms as reviewed. Terms people made are
never retired. These changes stand in the feed without a run and can be undone.

Every five minutes the vocabulary watch loop also reads each project's shared record since
its watermarks: at most 100 new items per sweep, never filling the pending cap past 400 so
people's messages keep room. Text already captured is not captured again. A document that
leaves the current knowledge (retired, rejected or removed) has its evidence withdrawn.
A document whose text the database refuses is logged with its ID ("Vocabulary cannot read a
document") and the others are read; it is tried again when knowledge changes, or a day later.
When nothing is read and more than one is refused for the first time, the round fails once and is
tried again five minutes later; texts refused before never fail a round.

Everyone who reads a project reads its terms, so a run learns only from what all of them may
read. A thread or document that is private or refused to someone, and what is written on it, is
not captured; when access is narrowed later, text already captured from it is withdrawn. A new
name a person gives Chief on such a thread waits, as in their private chat, until shared
material uses it.

A run leases up to 20 evidence items, and only as many as it can read whole (about 14 of the
longest): shared items, plus at most one author's private items, and runs in that author's isolated `vocabulary-dream:<project>` conversation. The
agent reads `vocabulary_dream_snapshot` (always small enough to reach the model whole: in a
large vocabulary the texts and the terms they name come in full, the other terms by name, and
a second read with `terms` gives any of those in full), proposes once with
`vocabulary_dream_propose`, and Studio checks each operation (see ADR 0012). Refused
operations are dropped with their reasons and the rest applies as accepted by **System
vocabulary**; evidence only dropped operations cited returns to the queue (three attempts).
A place in the code the snapshot did not offer is left out of its term (`leftOutAnchors`) and
the term is still judged. Only a term in the run's review slice can lose an anchor, be retired
or be marked reviewed (`not_in_review`), and only such a term shows what could be taken from it;
`unknown_target` is an ID of no term, `stale_target` a term that changed.
A batch is rejected whole only when its shape is wrong or nothing sound is left. A later
run over the same evidence sees what was refused. While a full batch still waits, the
project stays due (at most 24 runs a day). A run whose texts still do not fit one snapshot
ends without an answer, and an answer is refused until the run was given its snapshot, so no
text counts as read that the agent did not get.

A run over people's words leaves waiting commits alone, so a day of commits is one run. At most
100 runs in 24 hours read a project's code, folders and commits together. The number is fixed in the code. Beyond it the code waits in the same order
until the oldest of those runs is a day old, Studio logs a warning that names the project, and
people's words are still learned. Code that waits is not dropped for the pending cap, and its
30 days start again.

A run may relate two existing terms with `relateTerms` when one sentence of its cited
evidence names both as separate words; `same_as_in` names a term from the snapshot's
`otherProjects` (accepted terms the evidence names, by id and names only, of other projects the
run's member may read). A
shared name alone never relates terms. A relation only agent-written or private text states is
held like a name; an undone relation is not learned again, while the names it joined still are.

A brand-new name that only private or agent-written evidence uses is held until the code,
a person's own shared words or an accepted document uses it; when a person later writes a
held name, its evidence is read again. A new term that only names a code folder
("Discovery" for `discovery/`) is dropped as `folder_name` unless prose uses the name and its
definition says what the concept is rather than where it lives. A definition is supported by
shared evidence only: a private message can bring a name, not what a definition says.

Every project starts with seed terms Brief, Spec, Plan, Task and Release, applied by the
loop for projects that have none.

## Code inventories

Studio checks each project's code every 5 minutes and scans a commit once:

- Our Git: the project's selected Our Git repositories, at their base branch head,
  fetched one commit deep with Studio's Our Git credential. A repository Our Git cannot
  serve for the moment is skipped and tried at the next check.
- GitHub: the project's selected repositories (Settings → Source), at their default
  branch head, through the GitHub App.
- Local: an operator-approved checkout, for stacks without GitHub:

  ```sh
  STUDIO_VOCABULARY_SOURCES_JSON='[{"organizationId":"<org>","projectId":"<project>","repo":"acme/app","root":"/abs/path/to/checkout"}]'
  ```

  `cargo dev` passes this variable from the shell or `.env` to Studio. A local commit is
  the digest of the files read (`tree-<sha256>`).

`POST /api/v1/projects/<project>/vocabulary/inventory` (edit permission) scans now; what
changed is read with the project's other new commits. `GET` lists the newest scan of each repository.

## Operating

| Need | Do |
| --- | --- |
| Status | `read vocabulary/status` over the System MCP (also `vocabulary.status` from Chief): the REST status below plus each term with its origin, sources and the runs and agent builds that changed it, held names by reason (private-only names are counted, never named), evidence by source and by who wrote it, and 30-day convergence gauges (thread titles naming no term, avoided names in delivery, undo rate, duplicate and clash refusals, merges, dropped operations by reason, folder names dropped). `GET /api/v1/projects/<project>/vocabulary` returns schedule, evidence by state, last runs and reasons (a run that held private text says which rule refused which operation, without the names), held names by the same rule, inventories, 30-day changes, undos and corrections |
| Pause learning for a project | `PATCH /api/v1/projects/<project>/vocabulary/settings` `{"paused":true}` (approve permission). Capture continues; nothing is claimed |
| Stop capturing messages | `{"capture":false}`; existing evidence still expires |
| Drive a run now (test stacks) | `UPDATE vocabulary_settings SET next_due_at=now() WHERE project_id='<project>'` |
| The feed over MCP | `read vocabulary/changes[?limit=]`: each change with a plain `says` line; a retirement carries `retired.why` as one fixed kind (`unused_90_days`, `withdrawn`, `merged` with `mergedInto`, `person`). `read vocabulary/status` adds `convergence.retired` (30 days, by kind) and `relations.byKind` |
| Undo, Not a term, Correct | The feed, or `POST …/vocabulary/changes/<id>/undo`, `POST …/vocabulary/terms/<id>/not-a-term`, `POST …/vocabulary/terms/<id>/correct` with `{preferred, aliases, avoid:[{name,reason}], definition, instruction?, relations?:[{rel,term,project?}]}` (omit `instruction` or `relations` to keep them; empty clears) |

Evidence is kept 30 days unprocessed, at most 500 pending per project, not counting
code; excerpts are cleared when settled. Forgetting a private memory (ADR 0011) does not delete a term that
shared evidence still supports; a term resting only on withdrawn evidence (forgotten
private messages, retired or removed documents) with no resolving code anchor is retired by
the next review. Over the cap, agent-written items are dropped first and people's words last.

Only a run the model answered counts as an attempt. After three runs in all, evidence that
runs without an answer used up (not sent, out of time, a restart) is set aside: its text is
kept, no run starts for it, and the status counts it as `setAside`. The next answered run
gives it back to the queue, as far as there is room; a project with nothing else waiting tries
one item again a day after its last run. At most 500
items per project are set aside, apart from the 500 pending; beyond that they are dropped in
the same order, counted as `dropped` and logged. Retention runs on while text is set aside.
