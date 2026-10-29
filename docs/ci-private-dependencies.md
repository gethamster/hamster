# Private native dependency checks

The dependency graph check uses the exact pinned Adam Git source, not a saved
resolution result. System and Adam are private repositories; System's readers
were verified to already have Adam read access before publishing the cache.
GitHub disables deploy keys on Adam, and a System Actions token cannot read a
separate private repository. No credential or repository-policy change is used.

The private `ci-dependency-adam-f723b8a0ad77` prerelease in System contains a
shallow bare Git snapshot of upstream commit
`f723b8a0ad7799d4a6d7ecbc20c17ab7924cba23`. Earlier prereleases (for example
`ci-dependency-adam-0.1.27` and `ci-dependency-adam-753b9ebafdd2`) are kept
unchanged for their revisions. The reviewed
`.github/adam-source-cache.json` pins the asset SHA-256 and Git tree. The snapshot
contains the one source revision, no remotes, credentials, Git hooks, or external
object alternates. It is a build dependency cache, not a System product release.

CI downloads the asset with its existing System-only read token. Before Cargo
runs, the wrapper verifies its checksum, safely extracts regular files within a
bounded temporary directory, checks the exact commit/tree and shallow boundary,
and runs Git fsck. It then redirects only the pinned Adam repository URL to that
local snapshot. All Git network transports are disabled and the GitHub token is
removed from Cargo's environment. A missing or invalid cache fails the check;
it never falls back to accepting recorded dependency-graph evidence.

When updating Adam, prepare a new shallow snapshot from its verified upstream
commit, strip hooks and remote configuration, and verify that all System readers
still have access to the private source. Publish a new cache identity and update
the checksum, source revision, and tree together under review. Do not replace
existing cache assets. Keep GitHub's global Latest product release unchanged.
