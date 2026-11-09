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
projects and members link their GitHub accounts. For one Studio, create the App
with `cargo dev github-app --origin https://<studio host> --org <github org>` (add
`--public` when Studios for other GitHub accounts install it) and copy
its `studio.env` into the Secret: `STUDIO_GITHUB_APP_ID`,
`STUDIO_GITHUB_APP_SLUG`, `STUDIO_GITHUB_CLIENT_ID`,
`STUDIO_GITHUB_CLIENT_SECRET` and `STUDIO_GITHUB_PRIVATE_KEY` (the PEM, inline or
as a mounted `*_FILE`). All five are set together or not at all. When one App
serves many Studios under a shared domain, create it instead with
`cargo dev github-app --origin https://<domain> --public --org <github org>`: the
command registers `<origin>/api/v1/github/callback` for each `--origin`, so the
App's one callback is `https://<domain>/api/v1/github/callback`, not any Studio's
host. Set `STUDIO_GITHUB_CALLBACK_URL` to that exact callback in every Studio:
Studio then sends it as `redirect_uri` (GitHub answers `redirect_uri_mismatch`
for an App created with the Studio hosts instead) and prefixes each flow's `state`
with its host label, and that callback redirects the browser to
`https://<label>.<domain>/api/v1/github/callback`. Never enable wildcard callback
matching on a domain that also serves previews or other application code. The tenant
workspace also needs the `github-user` and `github-installation` provider
profiles from `apps/studio/server/examples/thread-minion/`. Sandbox access imports
them when it enrolls the workspace, into every gateway it enrolls (both with normal
sandboxes, `SYSTEM_SANDBOX_RUNTIME_MODE=dual`), and only when the workspace lacks
them; Studio may write providers of these types but not read or import their
profiles. A workspace enrolled by an earlier Access build gets them at its next
enrollment (`PUT /v1/tenants/{id}/workspace`; for hosted tenants, a tenant-manager
reconcile), so re-enroll it after upgrading Access.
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
