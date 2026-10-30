# Private native dependency checks

OSS CI uses one dedicated GitHub App with Contents read access to selected
`gethamster/oss-*` repositories. It has no repository write permissions and is
separate from product and runner administration identities.

The App private key is stored centrally in the encrypted organization Actions
secret `OSS_CI_APP_PRIVATE_KEY`. Its App ID is the organization Actions variable
`OSS_CI_APP_ID`. Restrict their selected consumer repositories to the OSS
workflows that need dependency access; initially only `oss-system` needs them.
Never commit the key or print credential values.

System's dependency job uses the pinned official `actions/create-github-app-token`
action to request a token restricted to `oss-adam` with Contents read permission.
GitHub installation tokens expire after one hour; the action also revokes its
token at job completion. Other OSS builds can use the same App and request only
the repositories required by their locked dependencies.

Before checking the build graph, `release_check.py fetch-dependencies` runs
`cargo fetch --locked` with the short-lived token. Its temporary Git credential
helper admits only HTTPS on `github.com` for the canonical Adam repository and
its existing legacy alias. The helper file contains no credential value and is
removed afterward. Missing credentials fail closed. Checkout does not persist
its repository credential.

The subsequent dependency check receives no SDK token and runs Cargo offline
against the prefetched sources. It still checks the actual dependency graphs
for both hosted Linux targets against the current manifest and lockfile.
Updating an Adam revision requires the normal locked source change; no source
archive upload or manual dependency-cache release is needed. Existing historical
cache release assets are retained and are no longer used by this workflow.
