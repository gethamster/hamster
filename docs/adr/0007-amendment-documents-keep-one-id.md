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
