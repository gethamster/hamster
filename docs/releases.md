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
