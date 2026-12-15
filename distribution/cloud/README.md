# Private cloud application profile

This retained cluster profile adds private Studio and an AX-backed native
runtime to the existing assembled GKE chart. It is distinct from the current
System/OpenShell execution design; its bridge and Run workloads retain their
own API and state contracts. It does not clear [production readiness](../../docs/readiness.md).
See [the delivery plan](../../docs/cloud-deployment-plan.md) for current deployment boundaries and qualification requirements.

Start with `../stack.example.json` and `../images.lock.example.json`. Supply the
actual cluster/project/context, required component Secrets and accepted image
identities. Add this object to the stack:

```json
{
  "applications": {
    "studio": {
      "enabled": true,
      "existing_secret": "studio-environment",
      "database_secret": "studio-database",
      "public_origin": "https://studio.private.example",
      "native_origin": "http://native-agent.hamster-system.svc.cluster.local:8080",
      "installation": "cloud"
    }
  }
}
```

Add `applications.studio.image` and `applications.studio.source_revision` to the
image lock, using the actual accepted Studio image `REGISTRY/studio@sha256:DIGEST`
and its complete 40-character System commit. Build from `apps/studio` using its
Dockerfile; record the real managed Artifact Registry receipt. Placeholders are
not deployable pins. Omit `applications` entirely to preserve the old profile.

Studio runs on port 8080, serves its own web assets from `/app/web`, uses only a
bounded `/tmp` emptyDir, and has no local metadata PVC. Its existing migrations
run against the externally provisioned PostgreSQL database. The distinct
`studio-database` Secret must contain `DATABASE_URL`, a PostgreSQL URL with
`sslmode=require`, `verify-ca`, or `verify-full`. Use a private database endpoint
and independently verify its server identity and restore policy. Consumers own
their logical databases, migrations and credentials; this profile does not
create or migrate shared databases.

The environment Secret must contain:

| Key | Owner/input |
| --- | --- |
| `STUDIO_GOOGLE_CLIENT_ID`, `STUDIO_GOOGLE_CLIENT_SECRET` | Real Google web client registered for the private HTTPS origin and `/auth/callback` |
| `STUDIO_BOOTSTRAP_SUBJECT` | Explicit invited owner Google subject; actual first Google login creates the owner |
| `STUDIO_HARNESS_SERVICE_SECRET` | Matching native callback/service secret, at least 32 bytes |
| `STUDIO_HARNESS_URL` | Qualified private branch-agent endpoint for retained legacy conversations; never the Runs API |
| `STUDIO_BACKEND_CREDENTIALS_JSON` | Existing organization/project/repository credentials and exact module tokens; each destination still authorizes them |
| `STUDIO_ORGANIZATION_EXECUTION_JSON` | Existing organization UUID routes with `tenantId`, `projectId`, `runtimeUrl`, `applicationId: system-agent`, and actual native `revision` |

Every organization route must use the declared private `native_origin` in the
selected Kubernetes namespace. The application still validates identities and
permissions. Keep existing UUIDs, real deployment revisions, session history
and explicit compatibility grants when moving an existing installation.
`STUDIO_BOOTSTRAP_ORGANIZATION_ID` remains an optional existing application
setting for a new chosen organization; it is not synthetic user creation.
`STUDIO_SMOKE_TOKEN` is rejected in the cloud profile. Do not commit Secret
values or model credentials.

Optional GitHub App settings let organizations connect GitHub repositories to
projects and members link their GitHub accounts. There are two setups, and
which one applies depends on who owns the App.

Key mode is for a local stack or
a Standalone installation that owns its own App: that Studio holds the App's
private key and client secret itself. Create the App with
`cargo dev github-app --origin https://<studio host> --org <github org>` (add
`--public` when GitHub accounts other than the App's owner install it) and copy
its `studio.env` into that Studio's Secret: `STUDIO_GITHUB_APP_ID`,
`STUDIO_GITHUB_APP_SLUG`, `STUDIO_GITHUB_CLIENT_ID`,
`STUDIO_GITHUB_CLIENT_SECRET` and `STUDIO_GITHUB_PRIVATE_KEY` (the PEM, inline or
as a mounted `*_FILE`). All five are set together or not at all: with only some
of them, Studio refuses to start.

Hosted instances that share one platform App use access mode, never key mode:
only sandbox access holds the App, in its `github_app` setting with the App's
ID, client ID, slug, shared callback, private key and client secret
(`packages/sandbox-access/README.md`). A Studio with none of the five settings
learns the App from sandbox access (`GET /v1/github/app`) the first time it needs
GitHub, keeps it, and learns it again whenever it shows the App or starts a
GitHub connection. While sandbox access holds no App, GitHub
settings say GitHub isn't set up; while sandbox access can't answer, a Studio
that already knows its App keeps using it, and one that knows none says
GitHub is unavailable. After sandbox access could not answer, Studio asks again
30 seconds later. After it answered that it holds no App, a page that shows the
App asks again at once, and token work asks again 30 seconds later, at least
once a minute. Nothing about GitHub goes into a hosted Studio's
Secret: a complete set of the five would put that Studio into key mode with the
platform's key, and some of them would stop it from starting. Key mode stays because an existing
self-hosted Studio cannot be moved to access mode without an outage: sandbox
access has never seen its members, so every repository waits until its binder
reconnects GitHub.

A hosted tenant can use its own GitHub App instead of the platform App. The
Integrations page, which an organization manager sees, has a GitHub App section
for an installation administrator. There they select Create your own
App (Studio sends System's manifest to GitHub, and GitHub returns the App to
this Studio) or Use an existing App (its ID, client ID, slug, private key and
client secret, with the callback `https://<label>.<domain>/api/v1/github/callback`).
The App Studio creates is public, as the platform App is, so that every member
can connect through it; the team can make it private on GitHub when every
member is in the organization that owns it.
Studio passes the key and client secret to sandbox access, which alone keeps
them and accepts them only when GitHub knows both as that App's; neither is
stored in Studio or in the tenant's Secret. Return to the
Hamster App goes back to the platform App. Links, installations and tokens
belong to one App, so the App changes only while nothing is connected.
Sandbox access enforces that where it makes the change: it refuses another
App while it holds a member's link, and Studio says so first. The
administrator first selects Disconnect GitHub for everyone, which disconnects
every installation and unlinks every member, and says what remains when a
running thread still holds a member's credential; it is then selected again.
It counts and clears every member sandbox access holds a link of, also one
who is in no organization and one whose link Studio does not show.
After the change, members connect GitHub again. The same App can be saved
again, with a new key or client secret, while GitHub is connected. If someone
connects GitHub while the administrator creates an App on GitHub, the App in
use does not change: the administrator disconnects GitHub for everyone and
creates the App again. GitHub makes an App only when its code is exchanged,
and a change refused before that exchanges nothing. In the rare case that a
member connected during the exchange, GitHub made an App: it is unused and
can be deleted on GitHub. Studio refuses all of
this while its sandbox access is older and cannot hold a tenant's own App.

Create the shared App once with
`cargo dev github-app --origin https://<domain> --public --org <github org>`: the
command registers `<origin>/api/v1/github/callback` for each `--origin`, so the
App's one callback is `https://<domain>/api/v1/github/callback`, not any Studio's
host, and its key and client secret go to sandbox access, not to any Studio.
Set that exact callback as `callback_url` in sandbox access's `github_app` (a
key-mode Studio that shares a callback sets `STUDIO_GITHUB_CALLBACK_URL`
instead). Studio then sends it as `redirect_uri` (GitHub answers `redirect_uri_mismatch`
for an App created with the Studio hosts instead) and prefixes each flow's `state`
with its host label. The platform dashboard (`oss-dashboard`,
`cmd/dashboard/src/github_callback.rs`) answers that callback: it forwards only a
`state` of `<tenant label>.<64 lowercase hex>` to
`https://<label>.<domain>/api/v1/github/callback` with the query unchanged, and
answers anything else with 404 after the member has already consented on GitHub
(or a friendly "finish in Studio" page when `state` is absent and an install
callback arrives). The shared App may enable "Request user authorization (OAuth)
during installation" so install and connect finish in one round trip, provided
the shared callback is the App's first callback URL.
A Studio whose address is not exactly `https://<label>.<domain>` (no port) cannot
be reached that way: it still starts, logs the mismatch as an error, and its
settings and readiness say GitHub cannot be connected. Never enable wildcard callback
matching on a domain that also serves previews or other application code.
A project's repository is bound by the member who chose it, and only when that
member's linked GitHub account can push to it (`write` or `admin`). Every token
stands on those binders and re-checks them first, in both modes, on the repository
GitHub names for the id being minted: a binder GitHub says cannot push unbinds the
repository with that reason in the audit record (`binder_cannot_push`), and a
repository no longer in the App's installation is unbound as
`repository_left_installation`; an unanswered check keeps every binding and stores
no new token. A binder who unlinks GitHub unbinds what they added, also recorded.
A repository whose binder never linked GitHub, or whose Studio user is gone, is
not removed: it gets no token, and GitHub settings say its binder must connect
GitHub. A manager who can push to it may instead remove it, save, and choose it
again, which binds it to them. Saving a project's repositories changes only what
the manager changed: every other repository keeps its binder. An installation
uninstalled on GitHub unbinds nothing either: its repositories get no token, and
GitHub settings say so until a manager installs the App again or disconnects it.
A binding is removed only on GitHub's own answer about that binder and that
repository (cannot push, or no longer in the installation) or on the binder's own
unlink, so a removed repository never comes back without someone choosing it
again. A missing or unlinked binder or an uninstalled installation says nothing
about anyone's write access, so those wait and resume once fixed. Either way no
token is minted until the check passes.
Connecting installations takes only those where the member can push to at least
one repository. A member lists and chooses only the repositories GitHub listed
them able to push to, with their own token, when they last linked GitHub; nothing
they reached is listed once they unlink. Reconnecting GitHub refreshes that list.
Only access mode derives which installations are connected from what linked
members reach, because there the key holder sits outside the tenant; a key-mode
Studio trusts its own connected installations, which an unlink leaves in place.
Key mode follows the same rule because without it a Studio manager could have
agents push to any repository the installation covers, whether or not anyone who
chose it can push; a self-hosted Studio's first upgrade therefore runs the audit
below.

Upgrading a Studio that holds its own App (key mode): its
`STUDIO_GITHUB_CALLBACK_URL`, when set, must now be exactly
`https://<host>/api/v1/github/callback` (`http` only on `localhost` or
`127.0.0.1`); with another path Studio stops at start-up with
"STUDIO_GITHUB_CALLBACK_URL must be https://<host>/api/v1/github/callback (http
only on localhost or 127.0.0.1)".

Upgrading a Studio that already has GitHub repositories (key mode): earlier
builds let an organization manager choose repositories without a linked GitHub
account and without checking write, and recorded nothing of what a member can
reach. As soon as the new Studio starts, its first rotation applies the rule above
to those choices, so check and fix the rows below before upgrading. A repository
whose chooser never linked GitHub, or
is gone, waits: Releases, vocabulary scans,
dependency preparation and pull request screenshots skip it, and threads keep it
only while their member's own GitHub token covers it. The project's installation
token stops covering it within the hour, or at once when the project also has a
repository that still mints or one that rotation removed. A repository whose
chooser can only read it is removed from its project, recorded as
`binder_cannot_push`, and one no longer in the App's installation as
`repository_left_installation`. Every member linked before the upgrade connects GitHub once
more before they can list or choose repositories; what they already chose keeps
minting. Before upgrading, list every chosen repository and its chooser
(read-only):

```sql
BEGIN READ ONLY;
SELECT o.slug AS organization, pj.name AS project, p.full_name,
       COALESCE(p.base_branch, p.default_branch) AS base_branch,
       u.name AS chooser, u.email, g.login AS chooser_github,
       CASE WHEN p.added_by IS NULL THEN 'waits: chooser gone'
            WHEN g.user_id IS NULL THEN 'waits: chooser must connect GitHub'
            ELSE 'check write' END AS after_upgrade
FROM project_repositories p
JOIN organizations o ON o.id = p.org_id
JOIN projects pj ON pj.id = p.project_id
LEFT JOIN users u ON u.id = p.added_by
LEFT JOIN member_github_accounts g ON g.user_id = p.added_by
ORDER BY o.slug, pj.name, p.full_name;
ROLLBACK;
```

For each `check write` row, `gh api repos/<full_name>/collaborators/<chooser_github>/permission --jq .permission`
must answer `write` or `admin`. Fix every other row before upgrading: the
chooser connects GitHub (Settings, GitHub account, Connect), or a manager who is
linked and can push to all of that project's repositories chooses them again.
On the build being upgraded, saving a project's repositories binds every one of
them to whoever saves, so that manager must be able to push to all of them, not
only the row being fixed. Removing a repository, saving and choosing it again
binds only that one, and only on the new build, after the upgrade.

Hosted instances get GitHub from platform steps alone: the App's private key and
client secret reach sandbox access, and sandbox access, on an image that knows
`slug` and `callback_url`, is configured with the App's ID, client ID, slug and
callback. Nothing is done per track or per instance: each Studio learns the App
on its next use of GitHub. This assumes no instance's environment holds any
`STUDIO_GITHUB_*` setting when this Studio arrives. Sandbox access exchanges authorization codes and mints
every token (`packages/sandbox-access/README.md`). Rotating the private key
happens in sandbox access alone; rotating the client secret also means every
member who linked GitHub reconnects once, because each member's gateway provider
keeps the old secret as refresh material. A Studio learns the App again
whenever it shows the App or starts a GitHub connection, so a changed or
removed App reaches it there without a restart; tokens always come from the App
sandbox access holds. To switch an existing Studio from key mode to access mode, nothing is
re-selected and nothing is removed, but sandbox access has never seen its members
or installations: each member who added a repository reconnects their GitHub
account once (Settings, GitHub account, Reconnect). In access mode an installation
counts as connected while a linked member reaches it, so that reconnect also
connects their installations again. Until then, a project's repositories get no
token, and GitHub settings say which member must reconnect. The tenant
workspace also needs the `github-user` and `github-installation` provider
profiles from `apps/studio/server/examples/thread-minion/`. Sandbox access imports
them when it enrolls the workspace, into every gateway it enrolls (both with normal
sandboxes, `SYSTEM_SANDBOX_RUNTIME_MODE=dual`), and only when the workspace lacks
them; Studio may write providers of these types but not read or import their
profiles. A workspace enrolled by an earlier Access build gets them when a member
next links GitHub: sandbox access imports any it lacks into every gateway before
it saves the member's credential.
`claude-subscription` and the other profiles remain an operator import; with
normal sandboxes, import `claude-subscription` into both gateways. Without a
profile, saving such a provider writes the primary gateway and then fails on the
normal one; once the profile is present, save again: the retry replaces the
primary provider in place and completes (`dual_tests.rs`).

The gateway imports a profile only when its id is missing, and enrollment never
updates a stored one, so updating the example does not change an installed one.
Installations that followed the release steps of
#804 (Before/After screenshots) re-imported `github-user` with an
`uploads.github.com:443` read-write endpoint and added `uploads.github.com:443` to
the hosted thread network ceiling (`hosted_network.operator_ceiling.tcp_allow`) for
`gh pr edit --attach`. Studio now writes a thread's walkthrough to the pull request
itself as the GitHub App, and nothing uses that host. On those installations,
replace the tenant workspace's `github-user` profile with the current example, which
has no `uploads.github.com` endpoint, and remove `uploads.github.com:443` from the
hosted ceiling.

The chart sets private module URLs for the Horde bridge, Releases and
Signals; credentials and the legacy Adam session endpoint come from the environment Secret.
The legacy endpoint must already support Studio's native session API and
`x-studio-assertion` authentication. Existing public OIDC Adam qualification
alone does not prove that contract. Keep each retained conversation's original
runtime binding; do not route it to Runs or a different application. Studio can access only
the bridge HTTP port on the Horde pod, never its mTLS control port. No public
Studio Ingress is installed. Operators supply a private HTTPS gateway in the
same namespace and label only its pods `system.horde.sh/studio-client=true`.
Native callback pods use `app.kubernetes.io/part-of=hamster-system` and
`app.kubernetes.io/name=native-agent`. These selectors grant network reachability,
not Studio authorization. The native Service must already enforce its own
private ingress and scoped authentication. The existing full OIDC-protected
Adam host remains the only public ingress.

Use the existing explicit `system cluster render`, `preflight`, `install` and
`status` commands with the private stack and image lock. Render performs no
network calls; preflight checks existing Secret contracts without printing
values. Status checks Studio rollout and private Service type along with the
existing modules. No cloud resources are changed by this repository candidate.
Helm readiness is not a sign-in, tenant isolation, native sandbox, Cloud Run or
end-to-end qualification receipt.


## Native application and cloud lifecycle

Add `applications.agent` to the stack with `enabled: true`, `existing_secret`,
`owner_secret`, `atespace`, and `storage_gib`. Enable `ax_management_tunnels` with
exact `api_pod` and `router_pod`; access is limited to those pods. The private
native origin must be `http://native-agent.NAMESPACE.svc.cluster.local:8080`.
The full cloud installation profile requires both applications.

Pin `images.applications.agent` with `image`, `source_revision`,
`application_revision` (`source:` plus the actual authored SHA256),
`native_deployment_id` (`build:` plus the actual SDK deployment hash), and
`sandbox_backend: ax`. Pin `images.dependencies.native_actor` with `image`,
`source_revision`, and `ax_revision` equal to the supported AX revision. Build
`discovery/native-cloud/Dockerfile` from the verified Linux AX package via the
`native-package` named context, and the actor image from
`sandboxes/ax-native/Dockerfile` using that package as `ax-native-actor`. The
package owns `bin/system-ax-sandbox` and its `sandboxActorSha256`; never copy an
unlisted binary or substitute deployment identities.

The native environment Secret contains `SYSTEM_AGENT_AX_TOKEN_SECRET`,
`SYSTEM_AGENT_INTERNAL_SECRET` and `ADAM_OAUTH_SECRET` (each at least 32 bytes),
matching `ADAM_STUDIO_SERVICE_SECRET`, and the same explicit
`ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON` as Studio. Its route revisions must
match the selected package, and optional assertion audiences must match Studio. The model owner Secret contains `access.json`, the
explicit access-only ChatGPT owner file; refresh credentials remain with the
owner. The init container copies it to a 0600 memory-backed file. Updating owner
access requires a scoped pod restart; the agent never performs owner refresh.
The chart sets private callback/tunnel origins, selected AX image, native state,
and expected deployment identity. Native history remains on one RWO PVC.

The unified Rust dispatcher accepts a private 0600 JSON configuration containing
`schemaVersion: 1`, `profile: cloud`, `stack`, and `images`. Its receipt supports
start/status/stop without rereading an unpublished checkout or deleting cloud
infrastructure. It saves candidate metadata before effects for recovery, then
records successful installation. Existing cluster rendering and production
readiness checks are reused. Managed registry/GCS/AX/PostgreSQL and legitimate
Secret identities are prerequisites; the installer does not bypass tenant
qualification or create a public Studio ingress.
