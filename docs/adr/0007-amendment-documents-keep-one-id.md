# ADR 0007 amendment: a knowledge document keeps one id across its versions

Status: accepted, 24 November 2026, as decision `8a7ff55c`
("A knowledge document opens on its current version, keeps its versions in a history panel,
and is revised in place instead of copied to a new path"). ADR 0007 itself is not in this
repository; the code cites it. This note records what changed in one of its rules.

## What ADR 0007 said

An accepted document is never changed in place. Any change to it is a new document that
supersedes it (`knowledge_files/amend.rs` published `<path>-amendment-<hex>.md`).

## What changes

1. A wording fix (`create knowledge/<id>/amendments`) by a person who may approve the
   document applies in place, as a new version of the same id. It stays accepted, keeps
   its decision record, and is written as a decision is (`apply_system_tx`), not published.
2. Any other change to an accepted document (an amendment by someone without approve, or
   `create knowledge/<id>/revisions`) is a pending version: a proposal file marked
   `supabuild.revises: <id>`. The accepted text stays current. Accepting the pending version
   writes it into the same id and marks the pending file superseded.
3. A rejected proposal may be revised back into a proposal under the same id
   (`lifecycle_guard`); its rejection stays in its receipts and history.
4. A genuinely different decision is still a new document with `supersedes`.

Unchanged: agents publish proposals only, and every decision is recorded at the revision the
person read. No table or migration was added. Under ADR 0015 a pending version maps to a
proposed `Document` with an edge to the document it revises.


## Knowledge dreaming

Knowledge dreaming is Chief’s background review of shared project guidance. Decision `60b1a5cd` gives it standing project authority for routine repairs. A project administrator who can edit and approve guidance can enable it and set its comparison budget in Settings → Project → Knowledge, and undo a repair from the document’s version history. A project without a grant keeps its existing publication and approval behavior.

A revision can consolidate several records. Once it takes effect, a historical record links to the surviving document and retains its own versions. An accepted decision may give exact partial replacements in `supabuild.replaces_passages`, using the target document ID, the unique `before` passage and an `after` passage quoted in the decision body. Chief checks the current versions and the project audience before committing. A merge can bring a topic up for comparison. Binding wording requires an accepted decision as its source.

Studio claims a review every twelve hours for each enabled project. **Run review now**
wakes the same scheduler. If a review is queued or running, Studio returns that review
and refuses a second start. Before claiming work, Studio checks for saturated connection
pools and lock waits on the tables used for knowledge publication and review. It checks
those tables again before publishing. Waits in unrelated tables or schemas leave the
review free to proceed.

Each claim starts an isolated Chief conversation using the usual chat runtime and model.
Chief can read shared published guidance, propose and publish one checked batch, and undo
only changes from this review. The batch can repair a passage using accepted evidence,
retire obsolete reference material or consolidate duplicate lessons. Studio checks the
grant, audience and revision before applying the batch.

Studio counts completed model steps from the conversation and records each change with
its action, documents and before and after revisions. Older receipts without a published
revision remain in history and no longer prevent Chief from reviewing the same pair.
Chief retries missed passage comparisons before the ordinary sweep, without advancing its
cursor. Only unchanged, still eligible pairs qualify. Those pairs counted toward earlier
windows, so a recovery review can retry up to 32 pairs within a 180 KiB document budget
(one oversized pair can run alone). The project limit still caps new comparisons and
changes. Studio skips pairs with pending revisions or no eligible replacement. It
sends the operative passages from each shared document once, in bounded pages.
Chief can request full text when a passage needs context. Chief can quote a rule
verbatim or cite the numbered sentences in that document. At publication Studio
resolves the references against the pinned revision and checks the full text for
unique, complete rules and a newer accepted authority.

A reference alone does not authorize removing a range of sentences, a list
or a qualifier. An inferred whole-sentence replacement must quote the newer
rule and change just one numeric value, in digits or words. The units and all
other bytes must match. For mixed guidance, Studio allows a splice only for
a simple affirmative clause separated by a comma. The subject must match
and the replacement must be a complete clause from the newer decision.
Only its first letter can change case. Every byte outside the cut must match.
Studio skips pairs with neither an eligible edit nor evidence of a displaced policy.

An explicit replacement in an accepted decision still applies all instructions
for its target together. A later citation alone cannot cancel these instructions.
Studio checks for a newer accepted replacement that actually overlaps the old
passage or the wording to be inserted. For an inferred repair, Studio follows
later accepted references and replacements. The last decision on each branch
must support the inserted wording.

If a later decision names the earlier one and indicates a policy changed,
Chief can still compare the passages even when no automatic edit fits. The
signal only nominates a pair. When Chief finds a direct conflict requiring
a broader amendment, it cites the older sentence and prefixes the newer
reference with a question mark (for example, `?@3`). Studio validates the pair
and resolves both quotes against the reviewed documents. It posts one note in
the older document’s discussion explaining why the wording stayed unchanged.
No one is addressed. The note cannot change accepted guidance or create an
undoable repair. The note and the comparison commit together, keyed by the
project and the fingerprints of both documents.

After the backlog, Studio checks explicit replacements first, then newer accepted
decisions that reference an older rule. A successful submission records the
comparisons and settles both the original and the repaired pair. An unchanged
pair stays settled, including after undo. Editing either
document changes the fingerprint, and another decision is a new source of evidence.
Ordinary reviews keep room for rotating previews of unlinked records, stale
references and duplicate lessons. With a budget of one, a submitted comparison
leaves the next window for the sweep.

An individual model step has taken over eleven minutes. Studio allows 45 minutes of
inactivity from the latest start, conversation event or submission. A review can span
several such windows while it makes progress. Studio counts each answered step once,
including responses recorded after a timeout. If the review stops, Studio saves and logs
the cause. A submitted batch stays completed with a warning if the summary times out or
fails. Once Studio records a failure or an idle timeout, it asks Chief to stop
that review's isolated turn and its tasks. A saved change survives cancellation
of the summary. Outside the transaction Studio retries until it observes a
terminal turn or the session is gone. It logs unconfirmed attempts and backs
off to 30 seconds between attempts. Each attempt has a 30-second deadline.
After 45 minutes Studio records an error if it still cannot confirm the stop.
The publishing process warms search after the commit.

Each scheduler can run up to four projects concurrently. A stalled review
occupies one slot. Each tick or manual wake still claims at most one review,
and the database allows only one queued or running review for a project.

Serving processes check committed repair heads and warm one search index per pass when
the database is free of contention. A reader that arrives earlier can reuse documents
indexed from the parent revision when their paths and immutable object references match.
Each read still checks current access.
