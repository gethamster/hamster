# Source connections

Studio owns repository connections and immutable thread repository bindings.
Managed Releases remains optional and does not authorize source access.

In Settings, **Instance → Integrations** manages shared GitHub App connections.
Instance also contains each project's settings group, with Source, Releases, and
Variables and Secrets. Organization → Projects manages the projects themselves.
Those pages apply directly to the project named by the group; their links retain
that project when opened or reloaded.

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
merge. Those Source operations are separate. Source settings exposes connection,
selection, submission review, and approval.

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

## Our Git review and merge

The operator configures `STUDIO_OUR_GIT_MERGE_TOKEN` for the Source service and
`STUDIO_OUR_GIT_READ_TOKEN` for release source reads. Configure the Git host so
only the Source principal can advance the selected base branch, and reject
non-fast-forward updates. Delivery's OpenShell token must not have that bypass;
the release token must be read-only. These service credentials never enter a
thread environment. Existing repositories and their stricter policies are retained.
Repository creation is available in Source settings when the installation also
configures `STUDIO_OUR_GIT_DELIVERY_TOKEN`.

Delivery starts on `threads/<thread UUID>` in its bound repository. Push that
branch, then submit its full commit SHA in Source settings. The API is
`POST .../source/our-git/submissions` with `operationId`, `threadId`, and `headSha`.
Source verifies the advertised head and that it includes the current base, and
freezes the base, head, and tree. `GET` on the same collection lists submissions;
`GET .../submissions/{id}` shows the frozen diff. Approve with
`POST .../submissions/{id}/approve` and the exact `headSha`. All operations require
project organization administration; a delivery push does not approve itself.

Studio's persistent Source worker records a deterministic merge identity before
pushing. It checks the expected base atomically and leaves changed inputs held
for reconciliation. A restart or uncertain push retries the same identity; an
already applied merge is recorded without pushing again. Finalized commit and
tree evidence goes into the Source merged-revision ledger even when managed
Releases is disabled. For Studio-managed Our Git releases, the private
`POST /internal/managed-releases/{tenant}/{project}/source-approval` readback must
confirm that exact ledger identity before a build can be queued.

## Create a repository

Choose **Create repository** in Source settings, enter a name and base branch,
and choose **Create and use repository**. Studio creates a README commit, protects
the base branch for the Source principal, rejects non-fast-forward updates, and
stores delivery access through the existing OpenShell provider. The UI selects
the repository after creation. Managed Releases is not required.

The operator supplies distinct authenticated principals through
`STUDIO_OUR_GIT_MERGE_TOKEN` (repository creation and policy administration) and
`STUDIO_OUR_GIT_DELIVERY_TOKEN` (delivery writes). Source derives an operation-owned
host name from the organization, requested name, and operation UUID; the user
cannot supply another host or an arbitrary repository path. The entered name is
shown in settings. Credentials never appear in the creation response or database.

`POST .../source/our-git/create` accepts `operationId` (UUID), `name`, and optional
`baseBranch` (default `main`). It reserves the operation before contacting the
host. Repeating the same request resumes or returns that repository; changing its
project, name, or branch conflicts. Creation accepts only an empty repository or
the exact initial commit for that operation, and preserves conflicting host
policies. It never overwrites another repository's contents.

Interrupted creation appears under **Finish creating a repository** after a
reload. **Resume creation** keeps the original operation identity. A lost final
response leaves the created repository available in the normal repository list.
The initial README does not itself trigger a release; subsequent approved thread
merges use the normal Source-to-Releases handoff.
