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
the system module. These identities publish the Releases service's own image;
System release images use the workflow below.

## System release images

[`release-images.yml`](../.github/workflows/release-images.yml) builds the
Studio, sandbox-access, model-broker, native agent, thread-minion and
team-workspace images. An operator dispatches it on `main` with a full
`source_commit` that is already on `main`, or another workflow calls it
(pass `secrets: inherit`). It builds and pushes only: it never signs, edits
`distribution/tracks.json` or promotes. Releases remains the only promotion
path.

| Input | Images | Defaults |
| --- | --- | --- |
| `images: tenant` | `platform-studio`, `sandbox-access` | |
| `images: native` | `native-agent`, `thread-minion`, `team-workspace` | agent `openai` / `gpt-6.1-sol`, environments `vertex` / `gemini-4-argon` |
| `images: model-broker` | `model-broker` | |

Each image builds in its own job on a heavy ephemeral ARC runner
(`oss-ubuntu24-x64`), with a dedicated Docker daemon that is pruned before the
build. Base images stay pinned by digest in the Dockerfiles and in
`scripts/release-images.py`, and every image carries the
`org.opencontainers.image.revision` label. Native images use the same
verified-bundle context Cloud Build used: `system.bundle` from the checked-out
commit, `sdk.bundle` from `gethamster/oss-adam`, which must contain the
`apps/agent/Cargo.lock` pin, plus the tracked recipes. `tag` defaults to the
source commit; the target repository has immutable tags, so a model-profile
variant needs its own tag.

Images are pushed to `us-central1-docker.pkg.dev/${SYSTEM_PROJECT_ID}/dashboard`,
the repository the release catalog already references. The job signs in through
GitHub OIDC as `SYSTEM_IMAGE_SERVICE_ACCOUNT` via the
`SYSTEM_IMAGE_WORKLOAD_IDENTITY_PROVIDER` provider. Both repository variables
are required. Set them from the oss-sre `release-automation` outputs
`image_service_account` and `image_workload_identity_provider`. That module
grants the account only `roles/artifactregistry.writer` on the repository,
through a separate `system-release-images` pool that admits only this workflow
on `main` and never shares the signing provider. Docker logs in with a
short-lived token in a temporary `DOCKER_CONFIG`. No other secret is added;
the Adam read token comes from the existing `OSS_CI_APP` GitHub App.

The `release-images` artifact, and the `images` output when the workflow is
called, contains one record per image: its `reference`
(`registry/name@sha256:…`), the tag it was pushed with, and an `artifact`
object `{uri, sha256, bytes}`. That object is the release-catalog
`kubernetes-linux-x86_64` shape, so its `uri` can go straight into
`distribution/tracks.json` and its digest into sandbox-access
`owner_placements`.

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
without starting Runs or promoting WALGIT main. The retained Run integration
incorporates the latest imported GitHub base head before validating and building
a combined checkpoint. Configure `walgit` and `github` as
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

## Publication and qualification

Publish each component through its owning repository's release workflow and
consume its verified source/artifact identity in System. A new System agent or
SDK release does not require a release of the separate retained Run service.
Older distribution catalogs can retain its existing immutable artifact.

Cloud Run, native process previews, source synchronization, and accepted promotion
must be qualified against their actual configured target. Preserve original
accepted proof bytes, request hashes, source refs, and release IDs during retry.
See [installation preflight](install.md#naming-upgrade) before a coordinated
acceptance-signing change. A previous component version or canary is not evidence
that the selected distribution is ready.
