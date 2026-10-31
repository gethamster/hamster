# Existing hosted installations

These immutable SQL files preserve the actual history in the hosted Studio image
`sha256:8c39e4eacd126b4638fe90bb28dba05e6ebb7f43cda62fe582727bbf95d09ab0`.
All 28 applied migration checksums, through version 29, were matched against
the deployed SQLx ledger before importing the historical source. This history
uses Studio function names and includes the early OIDC migration at version 29.
It differs from the independently released `legacy_migrations` history.

Never edit these historical files or rewrite an installation's SQLx receipts.
