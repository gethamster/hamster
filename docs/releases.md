# Releases target setup

Each tenant/project in the mounted Releases `config.json` names a Git remote,
required checks, an allowed GAR image prefix, and a Cloud Run target. Its
`cloud_run` object must specify `project`, `region`, `service`,
`preview_service_prefix`, `health_url`, and four distinct identity roles:
`builder_service_account`, `deployer_service_account`,
`runtime_service_account`, and `preview_runtime_service_account`. The account
names may be shared across tenant projects only under an intentional access
review. The source repository must permit a Releases fast-forward update to
`main`; a PR-required rule will hold native promotion.

On a new system project, OpenTofu creates the Releases GCP service account
and binds `hamster-system/releases` as its GKE Workload Identity principal. The
chart uses the `releases` Kubernetes ServiceAccount and its matching GCP
identity. For an existing cluster, create the equivalent GCP account and
binding first, and set `components.releases.gcp_service_account` to its email.
The installer checks that binding and that all four target accounts exist in
each named tenant project. It does **not** create tenant targets or grant
cross-project rights.

The system project also creates separate submitter and builder identities for
explicit Releases image publication, a private source/log bucket, and an
immutable-tag GAR repository. The submitter can create builds and add GAR tags;
the builder can publish images and write logs. Both have access to only the
system build bucket and repository for these operations. Give a named operator
`roles/iam.serviceAccountTokenCreator` on the submitter identity before using
the Releases `release-image` CLI, and pass the builder output as its full
Cloud Build service-account resource name. Existing installations must import
any manually created matching resources into OpenTofu state before applying
the system module.

Before admitting a tenant, grant the Releases workload identity only the
tenant-scoped ability to submit Cloud Builds, read required GAR metadata, and
impersonate the configured deployer. Grant the builder permission to build and
publish to the selected immutable-tag GAR repository. Grant the deployer
permission to update the named Cloud Run service and its preview service
prefix, using only the declared runtime identities. Provide the runtime and
preview identities their application-specific permissions separately. Verify
Cloud Build, Cloud Run, and Artifact Registry APIs are enabled in the tenant
project. Review the effective IAM policy and audit logs; a service-account
existence check alone is not proof of permission or isolation.

Use an isolated tenant canary to build one validated checkpoint, create a
private preview, reject an unauthorized Cloud Run invocation, promote the
accepted digest, verify the health URL, and repeat after a simulated lost
response. Check that the deployed revision reports the reviewed image digest
and that a changed Run or `main` head holds promotion. Keep the tenant disabled
until these observations pass.

## Manual native Adam image builds

`system build cloud request.json` with profile `adam` builds a reviewed full Git commit on the
existing private `horde-build` x64 node pool. It has no GitHub trigger and uses
no source bucket. The operator streams a `git archive` through the Kubernetes
API; local build output, uncommitted changes, and `node_modules` are excluded.
System owns this publisher, its configuration and receipts. The SRE repository
continues to own the cluster, node pools and ARC registrations.

Before installation, render and review the Namespace, ServiceAccount, cache PVC
and Job using a request with `"mode":"render"`, `"repo":"/path/to/adam"`, and a full `revision`. Apply only
the Namespace/ServiceAccount/PVC as installation resources. Enable the optional
`enable_native_adam_builder` IAM grant after review. It binds only the dedicated
`adam-publisher/adam-image-builder` identity to this system GAR repository.
The publisher has no Kubernetes RBAC and receives no provider credentials;
ordinary ARC runners remain unchanged. The builder runs Docker with privilege
inside this dedicated namespace, so only trusted, reviewed source belongs here.

The 200 GiB PVC is disposable build acceleration, with no recovery or HA.
Each Job uses a fresh source volume and the same persistent Docker/BuildKit
state, including Cargo registry, Git and target cache mounts. The operator
acquires an atomic lock before starting a Job; the CLI releases it only after
that Job and all its pods are verified stopped. If stopping or its response is
uncertain, reconcile the named Job before manually clearing the lock. Never
mount the cache concurrently. Pruning before and after builds includes unused
BuildKit/cache-mount records and targets 120 GB of retained cache. Admission
holds below 40 GiB free; a failed build remains a failure, not a publication.

For acceptance, run `"cache_only":true` on the reviewed commit twice as two separate
Jobs and private receipt paths. Confirm the first pod is deleted before the
second starts. Compare each receipt's `admissionSeconds` (scale-up and PVC
attachment), `compileSeconds`, and total `wallSeconds`; inspect build logs for
cache reuse. Both jobs build the shared native stage only once for the two
final targets. Do not claim a speedup until the second Job is measured.
No provider login or model request is necessary for image build verification.

After checks and merge, run without `"cache_only":true` on the accepted commit.
The images keep immutable `git-<sha>` tags, commit-derived `SOURCE_DATE_EPOCH`,
source/revision labels and output digests. Existing tags or uncertain registry
lookups hold publication rather than overwriting a digest. A partial publication
must be reconciled from its registry digests and Job logs before retrying.
Verify both source labels and anonymous health, UI/JS/WASM and access-denial
checks before pinning digests or deploying. Commit timestamps improve build
reproducibility; they are not a substitute for verifying actual image digests.
The persistent Docker driver requires containerd unpack during publication, so
the exporter does not rewrite layer timestamps. `SOURCE_DATE_EPOCH` stabilizes
image creation metadata; this path does not promise byte-reproducible layers.
Provenance remains enabled.

Artifact production is a separate stage from promotion. Installation,
preview update and deployment consume existing immutable image digests and
never invoke this builder. Use `"mode":"reuse"` and `"reuse_receipt":"/private/build-receipt.json"` with the
accepted `revision` to read their manifests/configs and verify those existing images' exact digest
and source labels, producing a handoff receipt without creating any Job or
running any build or downloading image layers. A mismatched or uncertain artifact identity holds promotion;
it does not trigger a rebuild. `artifactIdentityVerified` records identity
only. Runtime validation and required checkpoint checks remain distinct gates.

The narrow acceptance setup may add this GAR principal using `gcloud` before
OpenTofu adoption. Record the before/after repository IAM policy. Before enabling
this resource in an existing state, import its member at
`google_artifact_registry_repository_iam_member.native_adam_builder[0]` using
`enable_native_adam_builder=true` and the installation's existing reviewed
variable inputs. The import ID is the repository resource name, role, and
principal separated by spaces, for example:

```text
projects/horde-fleet/locations/us-central1/repositories/hamster-system roles/artifactregistry.writer principal://iam.googleapis.com/projects/697923010092/locations/global/workloadIdentityPools/horde-fleet.svc.id.goog/subject/ns/adam-publisher/sa/adam-image-builder
```

Do not run a broad infrastructure apply merely to adopt this one permission.

## Manual native Signals and bridge publication

`system build cloud request.json` uses the native publisher for two
fixed, accepted source profiles. `signals` builds Signals 0.1.4 from
`a6a852e57fb7ee9ded27e91ffa56432011a839d1`, and `signals-0.1.5` builds 0.1.5
from `746992c822b6f252ae51866de89ad66f0e6eb709`. `bridge` builds the System bridge
from `3007c93ddd446e1f2456919349baddf0a32e9bed`, embedding the accepted Horde
image pinned in `packages/system/src/build/cloud/render.rs`. New commits or base images require
a reviewed profile change.

The wrapper uses the existing publisher namespace, dedicated ServiceAccount,
x64 pool, 200 GiB cache PVC, pruning and admission controls, and the same atomic
lock. Adam and these services cannot attach that cache concurrently. It reuses
Job submission, bounded diagnostics, and confirmed-stop cleanup rather than
introducing a second lifecycle. Exact shell substitutions fail closed if the
underlying Adam build template changes. It creates no IAM resources, Cloud
Build jobs, GitHub triggers, or local images.

After checks, review, and merge, render the prospective Job first:

```json
{
  "mode": "render",
  "profile": "signals",
  "repo": "/path/to/signals",
  "receipt": "/private/signals-build.json",
  "cache_only": false
}
```

Save the request privately and run `system build cloud /private/request.json`.
Use profile `bridge` with its corresponding source repository for bridge builds.

The source repository must have its approved GitHub origin and contain the
profile's accepted commit in `origin/main`. Tracked source is streamed using
`git archive`; uncommitted files and local binaries are excluded. Set
`"mode":"publish"` to publish, or use `"cache_only":true` for a separate cache acceptance
Job. Installation resources and the reviewed GAR writer grant must already
exist. Keep the GAR repository's immutable-tag policy enabled.

Signals uses the immutable `0.1.4` tag; the bridge uses its immutable
`git-<accepted-sha>` tag. A preexisting tag is reconciled using registry
manifest/config reads, including exact source identity and the bridge's Horde
base label. Matching artifacts produce a receipt without a Job or layer
download; mismatches and uncertain lookups hold publication. The in-cluster
publisher also checks tag absence before writing, so a concurrent tag creation
holds the build. Registry identity checks follow a successful publication;
they do not imply runtime acceptance.

Use `"mode":"reuse"` and `"reuse_receipt":"/private/existing.json"` with the matching profile to verify
an existing receipt without source upload, build, or Job creation. Receipts
identify the profile, accepted source, immutable image digest, and verified
source/version/base labels. Keep private submission and diagnostic receipts
when reconciling interrupted publication. The shared lock remains held if Job
termination cannot be established; reconcile it before another build.

Publication is independent of rollout. Deployment consumes a separately
reviewed digest, and never runs either builder. These service profiles require
separate health, authorization, and integration canaries before their artifacts
are admitted to a live installation.

## GitHub and WALGIT synchronization

Keep each project's `git_remote` pointed at its registered WALGIT repository.
An optional `github` connection names `repository` as `owner/name`, a short
`base_branch`, an environment variable name in `credential_env`, and
`enabled`, which defaults to false. For example:

```json
"github": {
  "repository": "example/private-app",
  "base_branch": "main",
  "credential_env": "RELEASES_GITHUB_TOKEN_APP",
  "enabled": false
}
```

Mount the credential through the existing Releases environment Secret and add
its variable name to the Releases `required_secret_keys`. Keep token values out
of repository configuration, Git URLs, logs, and contract payloads. Give the
credential access only to the declared repository. Preflight validates the
connection shape; it does not prove GitHub permissions or branch policy.

Releases imports GitHub branch and open pull-request heads every 60 seconds
without starting Runs or promoting WALGIT main. Horde integrates the latest
imported GitHub base head when preparing a Run or release checkpoint, then
validates and builds the combined tree. Configure `walgit` and `github` as
separate remotes; Run branches track and publish to WALGIT.

After deployment health succeeds, Releases records a durable publication job
for the release merge commit and immutable `releases/<release-id>` tag. Only
fast-forward base-branch updates are permitted. If GitHub advances beyond the
release's ancestry, publication becomes held until a later validated release
includes those commits. A publication retry inspects remote refs and never
rebuilds or redeploys the artifact. Matching refs complete the corresponding
step; conflicting tags or protected-branch rejection require intervention.
Deployment success remains separate from publication status.

Enable one private repository only after proving its credential scope, GitHub
branch protection compatibility, WALGIT namespace policy, and authenticated
human access to WALGIT. Run the import, combined checkpoint, native release,
and identical GitHub commit/tag canary. Repeat with a concurrent GitHub merge,
a lost push response, a process restart, and partial branch/tag publication.
Retain the release identity and source/destination SHAs when reconciling each
attempt. GitHub events never authorize deployment.

### Published synchronization artifact

Releases v0.1.4 was published on September 30, 2026 from
`e60e7684b37be1a77e32e06e7055f4251428edb0`. The verified native artifact is
`us-central1-docker.pkg.dev/horde-fleet/hamster-system/releases@sha256:7d460de5ef12e2c13fda55e0605c42d8c6961770198ed6e13e836ae9421c9766`,
produced by Cloud Build `ba4a2e6b-e0a5-4116-b23e-50004454d856`. The public
example image lock records that digest and source commit. Private publication
receipts remain outside the repository.

An isolated native canary on September 30 completed three signed releases.
The first exported the identical merge commit to GitHub. A real GitHub pull
request merged after the second promotion and before its export, which held
base-branch publication.
The third validated release incorporated both the WALGIT release and updated
GitHub main, exported successfully, and let the next scheduled synchronization
complete the earlier held publication. All three immutable tags retained their
original release commits. Preview and deployed health checks returned 200,
each promotion reused its checkpoint's prebuilt image digest, and fresh-process replay preserved the
container identities without rebuilding or redeploying. The temporary daemon
was stopped; production readiness and production synchronization remain off.

The source compatibility minimums for the full interoperability flow are
Releases 0.1.4, Horde 0.6.24, and Adam 0.1.9. Those minimums do not assert that
all components have been published or deployed. Existing single-remote
projects remain supported, and GitHub synchronization defaults to disabled.
The example lock remains bootstrap configuration; enabling a tenant still
requires the GitHub interoperability and existing production readiness gates.
