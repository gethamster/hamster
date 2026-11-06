# Managed Releases configuration

Managed Releases is optional and off until a project administrator enables it.
Select one GitHub or Our Git repository and base branch in **Source**, then open **Releases**
and save the source-controlled recipe path, platform, and required checks. The
first save creates Releases configuration from that selected source. Existing
configured projects retain their source binding and optimistic revision checks.
**Build and publish** uses either an installation-configured artifact destination
or a source-controlled publication function. Instance **Updates** stays separate.

## Private service connection

The operator configures `STUDIO_MANAGED_RELEASES_URL`,
`STUDIO_MANAGED_RELEASES_TOKEN` (at least 32 bytes), and
`STUDIO_MANAGED_RELEASES_ORGANIZATIONS` (a JSON array of enrolled organization
UUIDs). Releases uses the same token as `RELEASES_API_TOKEN` and receives the
organization allowlist through `--enrollment-tenants`. New projects use their
Studio organization and project UUIDs without a separate per-project credential
entry. Existing `STUDIO_BACKEND_CREDENTIALS_JSON` grants remain authoritative
for explicitly bound projects.

To connect a Studio project to an existing release pipeline, its entry in
`STUDIO_BACKEND_CREDENTIALS_JSON` can include
`"releasesScope":{"tenantId":"release-tenant","projectId":"release-project"}`.
The entry remains keyed by the Studio project UUID, with that project's
`organizationId`, its original `tenantId`, and the existing `releasesToken`.
Releases uses the explicit scope after checking the original organization and
project grant. Delivery and Signals keep their existing project bindings.
Connected pipelines expose their build history and artifact downloads read-only.
Their owning control service continues to manage build settings and secret bindings.

Set `RELEASES_SOURCE_BROKER_URL` to Studio's private
`/internal/managed-releases` endpoint. Keep that service boundary private. Studio
uses its existing GitHub App credentials; the App installation must include the
selected repository. The source lease is restricted to that repository, with
read access to contents and pull requests. Studio rejects another project,
repository, branch, or service credential. Our Git uses the selected repository
and the operator-configured read-only token, with separate Source merge approval.
Source credentials do not enter settings
responses, release configuration, or build workers.

Run Releases and the `oss-sre/managed-releases/service.py` controller under the
installation's process supervisor, with persistent private state. Enable
`discover_projects` in the controller and omit project identity fields from its
runtime template. Releases reconciles the approved branch and the controller
picks up eligible builds automatically. GitHub must confirm the exact final PR
merge before dispatch; a thread push alone does not qualify. Disabling Releases
stops new dispatches and leaves Source usable.

Built-in publication destinations and their credentials are operator configuration
in Releases. Recipe functions use authorized project variables and secret bindings.
The controller receives source archives and returns artifact bytes and check
evidence. Publication retries reuse those retained artifacts.

## Build variables and secrets

Project and environment values are configured in **Variables and secrets**.
Environment entries override project defaults by name before consumer bindings
are applied. Saving **Releases** captures build variables and secret IDs/revisions;
replacing a secret requires another settings save before a new build can use it.
The settings screen shows pending changes. Build records contain no secret bytes.

An installation can enable generic build secrets with
`STUDIO_PROJECT_SECRETS_GCLOUD` (the absolute Google Cloud CLI path) and
`STUDIO_PROJECT_SECRETS_PROJECT` (the dedicated credential-storage project).
Studio sends secret bytes to Google Secret Manager through stdin and stores only
opaque references in PostgreSQL. The operator's CLI identity requires permission
to create, access, and disable secret versions in that project. Without these
settings, secret creation controls remain unavailable. Build, publication, and deployment consumers receive independent bindings.

A live, currently authorized release build lease is required to resolve the
captured secret versions. The controller streams those values to the isolated
Linux worker; Dagger receives anonymous memory-backed `Secret` inputs. The
source-controlled recipe maps each bound name in `secret_arguments` to its Dagger
argument, and declares `secret_versions_argument`. The recipe must use that public
version input to invalidate work that depends on a secret; `release-secrets.json`
in oss-releases demonstrates this contract. Secret deletion revokes its current
credential version and removes its binding. Historical build evidence is retained.

## Publication and deployment bindings

Secrets may be explicitly bound to Build, Publication, Deployment, or a selected
combination. Environment overrides are resolved before consumer permissions.
Saving Releases captures independent variables and secret versions for each
configured step. A build step receives only Build bindings.

Choose **Recipe function** under Publication to run the recipe's optional
`publication` function over the successful build's retained artifacts. Choose
**Build, publish and deploy** to run its `deployment` function only after
publication succeeds. Both receive `artifacts: Directory` and a public `execution`
JSON argument containing the stable operation ID, attempt, exact source, and
artifact digests/sizes. Recipes declare their variable and Secret argument names
per step. `secret_versions_argument` supports explicit cache invalidation.

Post-build attempts have separate leases, logs, and success/failure records.
Retrying a failed publication or deployment reuses the same operation ID and
existing artifacts. Scripts must reconcile that operation ID with the destination
before repeating an uncertain effect. The next attempt does not rerun build or
checks. Disabling managed Releases stops new step dispatch and credential leases.
The existing installation promotion and release-track policies are unchanged.
