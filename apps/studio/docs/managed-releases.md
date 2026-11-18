# Managed Releases configuration

Managed Releases is optional and off until a project administrator enables it.
Select one GitHub or Our Git repository and base branch in **Source**, then open **Releases**
and open **Builds → Build settings** to save the source-controlled recipe path, platform, and required checks. The
first save creates Releases configuration from that selected source. Existing
configured projects retain their source binding and optimistic revision checks.
**Build and publish** uses either an installation-configured artifact destination
or a source-controlled publication function. Instance **Updates** stays separate.

## Review and track visibility

The **Changes** view in Releases owns source review and merge. It discovers the
selected project's changes, keeps approval and merge separate from build,
publication, and deployment results, and retains imported-source review. Source
settings only connects and selects repositories. Source review remains available
when managed builds are disabled.

Changes offers table and kanban views with search and status/source filters. Open
a change to review its pinned diff and use **Approve and merge** in the review
header. An available Our Git revision first uses **Prepare approval** to freeze
the exact source identity. **Review imported source** opens a separate review
that approves existing history for builds without merging or moving a branch.

The **Builds** view lists build results separately from source review. Each build
is labeled with the commit subject from its branch, and the row names the
commit's author and a couple of the files that commit changed. The Time column shows when a build started or finished, and how long that took. Open a build to read those files, the recipe
and platform, any pinned inputs, checks, artifacts, logs, publication, and
deployment results. Build
settings have their own view; background updates preserve unsaved edits.

In **Signals → Incidents**, members who can read the linked Thread can follow
its release. Studio matches the Thread's approved repository, branch, commit,
and tree to a Managed Releases build for the incident's environment. Publish
mode needs a successful publication receipt, and deploy mode needs a successful
deployment receipt. The incident shows the build ID, commit, and verified artifact
digests. Recovery follows the incident's telemetry and closure rules.

The **Tracks** view shows the installation-wide published Developer
preview, Early release, and General release entries and automatic promotion
progress. It is independent of the selected project. The installed release is
reported separately: a published track entry does not prove that this installation
has adopted it. Track visibility does not grant a new promotion or update action.

An installation administrator can read `GET /api/v1/system/releases` and
`GET /api/v1/system/releases/candidates/{digest}`. Studio forwards those reads to
the same paths under Releases' private `/v1/system` API. The operator configures
`STUDIO_SYSTEM_RELEASES_URL` and `STUDIO_SYSTEM_RELEASES_TOKEN` (at least 32
printable non-space ASCII bytes). This token is separate from managed-project
credentials and must match Releases' dedicated system-reader token. Do not expose
the private endpoint or service token to browsers.

The response contains public track identities, component versions and source
commits, target artifact digests, feature defaults, and bounded promotion progress
and history. `installed` contains only the installed track, release ID, and
manifest digest, or `null` when no verified local snapshot is available. An
unconfigured connection returns `available: false`; a failed configured read is
an error rather than an empty track list. Project administrators without the
installation administrator binding cannot read these endpoints.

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
and the operator-configured read-only token, with separate source merge approval
in Releases.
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
to create, access, and disable secret versions in that project. A hosted tenant
sets `STUDIO_PROJECT_SECRETS_SECRET` (`projects/<project>/secrets/<secret>`)
instead: the tenant's own secret, which only that tenant's Studio can use. Studio
calls Secret Manager with the pod's identity, needs no CLI, and keeps each
credential as one version of that secret. Revoking a credential disables its
version. Without one of these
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

## Networks and build providers

Instance administrators connect Tailcat in **Settings → Networks**, then create
an external Dagger build provider using that Network. Only explicitly authorized
projects can select it in **Build settings**. The project choice also applies to
dependency preparation, independent of whether application releases are enabled.
An optional native macOS endpoint uses SSH over the same Network. Tailscale and
other provider capabilities are not part of this first implementation.

These connections share provider identity and lifecycle metadata. Network and
SSH secrets use the installation's existing Secret Manager configuration
(`STUDIO_PROJECT_SECRETS_GCLOUD` and `STUDIO_PROJECT_SECRETS_PROJECT`), never
OpenShell or browser readback. The native host key is pinned. Replacing a
connection creates a new entry and explicit project selection; disconnecting
leaves selections visible and unavailable rather than silently falling back.

Operators install the matching external controller and enable
`RELEASES_BUILD_CONNECTIONS=true` on both Releases services before assigning a
project. The controller requests `/v1/managed/{tenant}/{project}/execution`;
Releases resolves it through Studio's private
`/internal/managed-releases/{tenant}/{project}/execution` route. Existing scoped
service credentials authorize the lookup. The response and claim binding never
enter a sandbox. See the SRE managed-releases runbook for runtime setup.
