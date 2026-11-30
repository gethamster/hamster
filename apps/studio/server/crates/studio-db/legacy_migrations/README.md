# Existing installations

SQLx records a version and checksum for each applied file. A squash is a fresh
installation shortcut; it does not replace those receipts on an existing database.
The separately deployed hosted history, including its early OIDC migration,
is preserved in [hosted_migrations](../hosted_migrations/README.md) and selected
by its original version-3 checksum.
`studio migrate` recognizes the original version-1 checksum and continues this
append-only history. It never edits, deletes, or baselines migration ledger rows.

- 0001–0033 follow the released history at System
  `27e6cc21671f71efe5ccf45650d53873de604bc2`, including native Vertex at 0033.
- 0034–0045 apply the knowledge/team changes squashed from the parallel history
  at `3e412b12bb1008fa49b2579c96a512a34044e692^` (its 0033–0044).
- 0046 adds the current session column and copies retained identifiers without dropping or changing the legacy column.
- 0047–0052 apply the already released post-baseline changes at their historical
  upgrade positions.
  Baseline 0004 is already present as historical 0033; it is not reapplied.

Terminology-only source revisions have exact previous/current SHA-384 pairs in
`../migration_revisions.csv`. The reader accepts those recorded receipts without
changing the database ledger. Every other checksum difference remains an error.
Append each new behavior migration once in
`migrations/`, created with `scripts/migrations.py new` (a UTC timestamp version,
above every history). All installation histories then apply that same common
suffix through SQLx.
Do not reintroduce old document-store deletion: legacy checkpoint/update/grant
and accepted-head tables retain their contents for recovery. Equivalence tests
compare every required current object while explicitly retaining those four
retired tables.

Upgrade during a quiesced maintenance window with a verified database and state
backup. Run `studio migrate`, then start with `STUDIO_MIGRATE=verify`. Checksums,
unknown history and dirty migrations remain errors. Interrupted transactional
migrations roll back and resume through SQLx. A binary rollback to a pre-baseline binary requires restoring the matching pre-upgrade database and runtime
state; replacing the executable alone is not a supported rollback.
