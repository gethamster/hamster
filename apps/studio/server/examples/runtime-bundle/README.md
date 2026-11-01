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

For Kata's whole-VM isolation profile, explicitly select `kata-policy.yaml` for
both roles instead. This policy requests no guest egress or guest-native path,
process, or executable controls. Kata continues to enforce its outer VM, storage,
resource and network boundary; it does not claim that guest root cannot change a
file inside that VM. Unsupported policy requirements must still fail admission.

Configure the trusted owner with `SYSTEM_AGENT_MODEL_BROKER_URL`,
`SYSTEM_AGENT_MODEL_BROKER_TOKEN_FILE` and `SYSTEM_AGENT_MODEL_BROKER_CA_FILE`.
Use an exclusive, verified HTTPS broker endpoint and private credential file.
The owner enables the fixed guest-loopback model relay in each boot; the guest
receives no broker, provider or cloud credential. Do not attach OpenShell model
credential providers to these deny-egress sandboxes. Independent coding services
that need internet access are outside this policy's capabilities.

Studio retains the existing public Vertex binding and finite policy. Select
`STUDIO_VERTEX_TRANSPORT=broker` and a separate private
`STUDIO_VERTEX_BROKER_AUTHORITY`; enroll the same connection and revision in the
trusted model broker. The broker alone claims each single-use permit and reports
usage. Each permit is bound to the originating sandbox generation; admission and
ongoing authorization reject a retired binding. Ordinary native installations
continue to use `STUDIO_VERTEX_TRANSPORT=native`.
