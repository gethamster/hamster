# Managed Releases configuration

Managed Releases is optional and off until a project administrator enables it.
Select one GitHub repository and base branch in **Source**, then open **Releases**
and save the source-controlled recipe path, platform, and required checks. The
first save creates Releases configuration from that selected source. Existing
configured projects retain their source binding and optimistic revision checks.
**Build and publish** is available only when the installation has configured an
artifact destination for that project. Installation **Updates** stays separate.

## Private service connection

The operator configures `STUDIO_MANAGED_RELEASES_URL`,
`STUDIO_MANAGED_RELEASES_TOKEN` (at least 32 bytes), and
`STUDIO_MANAGED_RELEASES_ORGANIZATIONS` (a JSON array of enrolled organization
UUIDs). Releases uses the same token as `RELEASES_API_TOKEN` and receives the
organization allowlist through `--enrollment-tenants`. New projects use their
Studio organization and project UUIDs without a separate per-project credential
entry. Existing `STUDIO_BACKEND_CREDENTIALS_JSON` grants remain authoritative
for explicitly bound projects.

Set `RELEASES_SOURCE_BROKER_URL` to Studio's private
`/internal/managed-releases` endpoint. Keep that service boundary private. Studio
uses its existing GitHub App credentials; the App installation must include the
selected repository. The source lease is restricted to that repository, with
read access to contents and pull requests. Studio rejects another project,
repository, branch, or service credential. Secret values do not enter settings
responses, release configuration, or build workers.

Run Releases and the `oss-sre/managed-releases/service.py` controller under the
installation's process supervisor, with persistent private state. Enable
`discover_projects` in the controller and omit project identity fields from its
runtime template. Releases reconciles the approved branch and the controller
picks up eligible builds automatically. GitHub must confirm the exact final PR
merge before dispatch; a thread push alone does not qualify. Disabling Releases
stops new dispatches and leaves Source usable.

Publication destinations and their credentials are operator configuration in
Releases. The controller receives source archives and returns artifact bytes and
check evidence. Publication retries reuse those retained artifacts.
