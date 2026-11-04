# Source connections

Studio owns repository connections and immutable thread repository bindings.
Managed Releases remains optional and does not authorize source access.

`GET /api/v1/admin/organizations/{org}/projects/{project}/source` reports the
current provider and repository selection. For Our Git it also reports the
connection's revision and availability state, without credential values or
broker provider names. The endpoint requires organization administration.

## Our Git enrollment

Our Git enrollment is available to organization administrators through
`POST /api/v1/admin/organizations/{org}/projects/{project}/source/our-git`.
The request contains `operationId` (UUID), `fullName` (`owner/repository`),
`baseBranch`, and `token`. Keep the operation ID and public configuration fixed
when retrying. A completed retry returns the existing repository identity.

The installation supplies `STUDIO_OUR_GIT_URL`, the Our Git server origin with
no path, credentials, query, or fragment. `STUDIO_OUR_GIT_ALLOWED_IPS` optionally
supplies a JSON list of exact service IP addresses. Plain HTTP requires explicit
private addresses. Loopback, link-local, wildcard, and multicast addresses are
not valid credential destinations. Existing sandbox-access configuration must
point to an OpenShell installation supporting the `our-git` provider profile.

Enrollment verifies that the credential can read the requested branch before
storing it through OpenShell. PostgreSQL contains public connection metadata and
provider identities; responses never include the token. A failed or interrupted
enrollment retains its operation identity and can be retried. Source providers
are excluded from model-provider listing and selection.

Enrollment does not select the repository, attach it to a thread, or approve a
merge. Those Source operations are separate. Our Git settings remain unavailable
until the approval flow is implemented.

`PUT /api/v1/admin/organizations/{org}/projects/{project}/source/our-git/selection`
selects an enrolled repository using `{ "repositoryId": "UUID" }`. It affects new
threads. Existing threads retain their source identity and credential binding;
credential revocation still stops future access. Selecting GitHub clears the
Our Git selection without rewriting retained thread bindings.

## Merged revisions

`POST /api/v1/admin/organizations/{org}/projects/{project}/source/github/refresh`
reads the project's selected GitHub branches using repository-scoped App tokens.
Only a completed pull request whose final merge commit is the branch tip can
produce an observation. The repository ID, branch, commit, tree, PR reference,
and merge time are retained together. Duplicate observations keep one identity;
conflicting evidence cannot replace it. The request reports repositories that
could not be read so they can be retried without losing successful records.

`GET /api/v1/admin/organizations/{org}/projects/{project}/source/merged-revisions`
returns the 50 most recently observed revisions. Both operations require
organization administration. They work independently of managed Releases and
never modify source refs or start a build.
