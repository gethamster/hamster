# Hosted generic-guest runtime bundle

Build this credential-free image from a clean System checkout with the locked Adam
source at `adam/`, the crate path overrides in `adam-override.toml`, and the
verified Linux OpenShell CLI at `openshell`. Supply its checksum as
`OPENSHELL_SHA256`, the clean System commit as `SOURCE_COMMIT`, and the immutable
Studio image providing web assets as `STUDIO_IMAGE`.

Run the lifecycle owner with `--runtime-bundle /opt/system-runtime`, the
operator-selected generic guest image, `--policy` pointing to `minion-policy.yaml`,
and `--workspace-policy` pointing to `chief-policy.yaml`. The policies authorize
the staged executable paths. The owner verifies the bundle inventory before
uploading it through OpenShell and starts the single `system-agent` executable with the matching Chief or
Delivery compiler output inside the generic guest. Credentials remain in the existing per-generation boot
channel and are never included in the image or bundle.

This image is a verification artifact, not a release-track selection. It must not
replace a tenant runtime without the normal deployment and release authorization.
