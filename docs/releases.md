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
System component releases use Foundry.

## Project build providers

Instance administrators connect build providers in Settings and choose each
provider's concurrency (1–32 jobs, default 1) and supported target platforms.
Linux targets use Dagger; macOS ARM64 requires the configured native SSH worker.
Project settings keep an ordered list of authorized providers. Controllers try
compatible ready providers in that order; unavailable providers remain visible
in Settings and are excluded from execution candidates.

The trusted execution endpoint retains its first-provider fields and adds an
ordered `connections` list with `binding`, `capacity_key`, `concurrency`,
`platforms`, `network`, `dagger`, and `native`. An unconfigured project returns
`null`; a configured project with no available providers returns an empty list.
Capacity keys hash the Tailcat server address, so Dagger/native jobs and provider
aliases on the same host share slots. Give aliases the same concurrency limit.
Existing single-provider selections remain valid. Settings accepts ordered
`connectionIds` or the previous `connectionId`, but not both.

## Tenant iteration

Commit the smallest complete change to canonical `main` through the existing
accepted-main operation. Foundry builds the changed source and inputs once.
Use the successful build's retained artifacts and its published candidate
selection for the intended tenant. Keep this delivery on the requested tenant.
Broader release-track promotion follows its own requested destination.

Select the exact published candidate through the tenant-manager's existing
runtime API. Read `GET /v1/tenants/{tenant_id}/runtime`, then call
`PUT /v1/tenants/{tenant_id}/runtime` with the observed `desired.generation` as
`expected_generation`, the selected `track`, and its `candidate_digest`.
Use the existing authorized tenant-manager identity. This explicit runtime
selection requests deployment to that tenant after artifact publication.

Read the same runtime resource until `observed.applied_generation` matches the
requested generation, `observed.manifest_digest` matches the selected candidate,
and `observed.status` is `ready`. Confirm the intended component revisions, then
exercise the affected user journey through normal tenant authentication. Watch
its correlated traces and errors during the smoke. Through the System MCP,
`read signals` lists the project's telemetry scopes, `signals/traces` selects
the smoke's time window, and `signals/traces/<traceId>` returns its spans.
Use the existing smoke tools for the affected journey and retain its operation
or trace IDs. Repair an observed failure and rerun the affected smoke.

Record commit creation, acceptance on `main`, build start and finish, deployment
readiness, and smoke completion. Report commit-to-working-tenant time through
the passing smoke, with the tenant, revision, candidate digest, and stage delays.
Guidance-only changes publish with their accepted source update.

## System component releases

Enroll public service projects in Foundry's Releases controller. On each
accepted source revision, Releases builds only the enrolled component. Start
with Linux x86_64 and publish the named artifact directly to R2. A successful
upload produces an immutable receipt that the runtime publisher uses to advance
one component and target in public developer preview.

Set the exact public output basename in the controller's private
`r2_publication` enrollment and keep the owning recipe's required build checks
enabled. Releases verifies the worker's check evidence before publication.
Publication and deployment reuse the successful build's retained artifacts,
including during retries. Keep the R2 writer and signing identities with the
trusted controller. Run target and runtime qualification after reading back
the published preview selection.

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
