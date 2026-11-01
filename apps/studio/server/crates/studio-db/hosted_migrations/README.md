# Existing hosted installations

These SQL files follow the actual history in the hosted Studio image
`sha256:8c39e4eacd126b4638fe90bb28dba05e6ebb7f43cda62fe582727bbf95d09ab0`.
All 28 applied migration checksums, through version 29, were matched against
the deployed SQLx ledger before importing the historical source. This history
uses Studio function names and includes the early OIDC migration at version 29.
It differs from the independently released `legacy_migrations` history.

Terminology-only source revisions are recorded as exact previous/current SHA-384
pairs in `../migration_revisions.csv`. They do not rewrite SQLx receipts; every
unrecognized checksum still fails verification.

Versions 30–53 apply the same missing work as the original legacy chain's
29–52, shifted once because hosted version 29 already owns OIDC identity.
Version 64 converges the existing security-parent function name without replacing
its body or triggers. The
federation and local-auth constraints retain existing OIDC/recovery sessions.
Hosted version 56 adds the remaining dedicated-identity tables without
recreating existing identity rows. Other migrations above 53 come directly
from the common `migrations/` directory.
