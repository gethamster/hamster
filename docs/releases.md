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

`./scripts/build_adam_images.py` builds a reviewed full Git commit on the
existing private `horde-build` x64 node pool. It has no GitHub trigger and uses
no source bucket. The operator streams a `git archive` through the Kubernetes
API; local build output, uncommitted changes, and `node_modules` are excluded.
System owns this publisher, its configuration and receipts. The SRE repository
continues to own the cluster, node pools and ARC registrations.

Before installation, render and review the Namespace, ServiceAccount, cache PVC
and Job using `--render --repo /path/to/adam --revision <full-sha>`. Apply only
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

For acceptance, run `--cache-only` on the reviewed commit twice as two separate
Jobs and private receipt paths. Confirm the first pod is deleted before the
second starts. Compare each receipt's `admissionSeconds` (scale-up and PVC
attachment), `compileSeconds`, and total `wallSeconds`; inspect build logs for
cache reuse. Both jobs build the shared native stage only once for the two
final targets. Do not claim a speedup until the second Job is measured.
No provider login or model request is necessary for image build verification.

After checks and merge, run without `--cache-only` on the accepted commit.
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
never invoke this builder. Use `--reuse-receipt <build-receipt.json>` with the
accepted `--revision` to read their manifests/configs and verify those existing images' exact digest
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
