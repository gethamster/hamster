# Tenant System on shared Kubernetes

This profile runs the same Studio and native System application packages in a
pre-provisioned tenant namespace. Infrastructure owns `team-<tenant>`, its
PostgreSQL server, namespace policies, public standalone NEG/backend and the
corresponding `sandbox-<tenant>` namespace. Do not apply this chart and the
Terraform tenant application resources to the same objects simultaneously.
Use this chart for independent/self-hosted installs; hosted provisioning uses
its equivalent reviewed Terraform manifests.

Both application images and the sandbox guest image must be immutable digest
references. The native image is built from the verified package with
`apps/agent/scripts/package.sh --sandbox-backend openshell`. The existing
`discovery/containers/native-package/Dockerfile` can build the package and
`discovery/native-cloud/Dockerfile` runs it. The name of that runtime Dockerfile
is retained for compatibility; an OpenShell package does not contain an AX
actor or require the AX node tunnels. `SYSTEM_AGENT_EXPECTED_DEPLOYMENT_ID` must
match the produced package. The launcher refuses an overridden backend.

The [release images](../../docs/releases.md#system-release-images) workflow
accepts `model_provider` and `model_id` inputs for the native agent. They become the package's frozen model profile and are checked
by its verifier and launcher. The defaults remain `openai` / `gpt-6.1-sol`.
The Claude pilot uses `anthropic` / `claude-haiku-5-5`; qualify that exact package
and retain its generated revision and deployment ID before installing it.

The sandbox-access image uses the repository root as its Docker context. Its
recipe copies `packages/sandbox-access`, `packages/identity`,
`packages/github-authority`, and the pure shared
profile crate under `apps/agent/extensions/sandbox-network-profile`; it does not
build Studio or link the Adam SDK. Both consumers retain their existing lockfiles.

## Inputs and secrets

The chart's `values.yaml` contains only deployment configuration and existing
Secret names. Supply at installation:

- `tenantId`, `publicOrigin`, and `images.studio` / `images.agent` / `images.nginx`.
- `native.applicationRevision` (`source:` plus the verified package source
  digest) and `native.deploymentId` (`build:` plus its verified deployment ID).
- `native.guestImage`, `native.workloadTemplate`, and
  `native.workloadTemplateVersion` from the operator-provisioned OpenShell
  workspace. The template must have the independently qualified deny-all
  policy and resources. The backend never authors a weaker policy to launch.

For new Foundry installations, configure the access service with separate normal
and Docker-capable gateways. The existing `native.guestImage`, `workloadTemplate`
and `workloadTemplateVersion` values are the normal enrollment pins; also supply
`native.dockerGuestImage`, `native.dockerWorkloadTemplate` and
`native.dockerWorkloadTemplateVersion` together from the same operator enrollment.
New sessions then start on normal compute and request Docker promotion through
that authenticated access service. The chart accepts no caller-selected gateway
or driver settings. Omitting the complete Docker tuple preserves an existing
single-runtime installation; it does not enable automatic promotion.

With the tuple configured, the owner policy ConfigMap must also contain
`standard-thread-minion.yaml` and `standard-team-workspace.yaml` from the same
release, alongside the existing Docker policies. They retain filesystem and
Landlock restrictions. If identity JSON files reference a private issuer CA,
place its public PEM in the optional `runtime-identity` key `issuer-ca.pem`; each
process copies it into its private identity directory with mode 0600.

Use `helm template NAME distribution/tenant --namespace team-ID -f PRIVATE.json`
before applying. Private values, live Secret resources, plan files, tokens,
certificates, application databases and runtime transcripts never enter Git.

Chart version 0.3.0 uses the same private identity-file contract as hosted
provisioning. Configure these existing Secrets before installation:

| Secret | Required content |
| --- | --- |
| `studio-env` | Studio configuration, the System signing root, exact issuer/audience, exchange client ID and organization routes |
| `native-env` | Runtime configuration, canonical System session principal, System public verification key and runtime callback signing key; no System root or database credential |
| `runtime-identity` | `studio.json`, `studio.secret`, `runtime.json`, `runtime.secret`, `api.secret`, and `exchange.secret` |
| `tenant-identity` | Zitadel provisioning `service-key.json`, available only to Studio |
| `postgres` | `DATABASE_URL` used by Studio |
| `platform-ca` | `ca.crt`, the trusted CA for the private access endpoint |
| `studio-tls` | `tls.crt` and `tls.key`, tenant private listener certificate/key with its `studio-internal` DNS SAN |

The identity JSON files use `system-identity::ServiceClient`: exact issuer,
subject and audience, OAuth client ID, and private credential-file paths. File
paths resolve beneath `/run/system-identity`. Init containers copy only each
process's selected files into a memory volume with mode 0600; the runtime never
receives Studio's provisioning or exchange credential.

An agent process may reach its issuer through an in-cluster HTTPS listener instead
of the public issuer address. Set `SYSTEM_ISSUER_TRANSPORT_ORIGIN` to an origin on a
`.svc.cluster.local` Service name and `SYSTEM_ISSUER_TRANSPORT_CA_FILE` to the CA that
signs its certificate, for example `/etc/platform/ca.crt` from `platform-ca`. The
listener must send the identity routes to the issuer when the `Host` header is the
public issuer host. This chart's `studio-edge` listener does not, so leave both unset
here. Hosted tenants use `https://studio-internal.<namespace>.svc.cluster.local`;
see [identity and transport](../../docs/identity-and-transport.md).

The native owner-route configuration must agree with the package identity and
Studio routes. `SYSTEM_SESSION_PRINCIPAL` identifies the actual Studio signer.
`SYSTEM_SESSION_VERIFY_KEY` and `SYSTEM_CALLBACK_SIGNING_KEY` are directional
P-384 keys (`p384:` values); the latter identifies the runtime signer when it calls System.
The System signing root stays in `studio-env`. Never copy `studio-env` into
`native-env`. A route records the tenant, project, runtime URL, application ID
and verified application revision.

The selected model provider also requires its own documented credentials.
For ChatGPT owner access use the existing mounted owner-access file contract;
for other supported providers use their scoped secret environment variables.
No model-provider token is sent into the untrusted guest by this backend.

The native container uses `/data/native` for persistent application state and
`/data/native/observations.jsonl` for the existing observation spool. Both
containers are non-root, use read-only root filesystems, have bounded `/tmp`,
and do not mount a service-account token, host directory, device or Docker socket.
There is no worker node-pool selector; Autopilot can schedule these workloads.

The nginx sidecar exposes public port 8081 (blocking `/internal`) and private
TLS port 8443. The public `studio` Service maps 8080 to the public listener;
`studio-internal` maps 443 to TLS. `studio-app` preserves the existing
same-tenant native-to-Studio HTTP transport on port 8080. Infrastructure must
restrict that direct application port to the native-agent Pod and allow the
private TLS port only from the enrolled sandbox access proxy. Do not grant
broad namespace or cross-cluster ingress to the direct application port.

## Runtime boundary

`SYSTEM_AGENT_SANDBOX_BACKEND=openshell` selects the native implementation of
Adam's `SandboxBackend`. It calls the qualified System OpenShell 0.1.6-system.1 gRPC API through the private
access proxy. Required configuration is:

- `SYSTEM_AGENT_OPENSHELL_ENDPOINT`: TLS origin of the private access proxy
  (the chart's required `native.sandboxEndpoint`).
- `SYSTEM_AGENT_OPENSHELL_WORKSPACE`: this tenant's pre-provisioned workspace.
- `SYSTEM_AGENT_OPENSHELL_WORKLOAD_TEMPLATE` and
  `SYSTEM_AGENT_OPENSHELL_WORKLOAD_TEMPLATE_VERSION`: approved template identity.
- `SYSTEM_AGENT_OPENSHELL_IMAGE`: approved guest image digest.
- `SYSTEM_SERVICE_IDENTITY_FILE=/run/system-identity/runtime.json`,
  `SYSTEM_AGENT_OPENSHELL_CA_FILE`, and `SYSTEM_AGENT_STATE_DIR`.

The runtime obtains short-lived tokens from its tenant's Zitadel instance. The
gateway admits that exact issuer/subject pair through its private federation
registry. This profile does not consume a static OpenShell bearer token.

Creation sends an explicit version-1 VM policy with no native filesystem,
process, or network subpolicy fields. It keeps the selected workload template
and its externally enforced VM controls authoritative.

The initial backend handle performs no remote provisioning until the verified
Studio session hook supplies actor, organization, conversation and project
routing identity. Each RPC carries that context and a fresh operation UUID;
mutating operations also have OpenShell request IDs. The proxy resolves the
conversation to its actual Casbin resource and derives tenant/workspace from
its configured service-identity mapping.

The pinned Adam SDK skips an already completed `on_session` hook after process
restart. Therefore reconnect metadata persists the verified **initiating**
identity as well as the exact sandbox UUID, template version and guest image.
Reconnection and every later operation reauthorize that identity at the access
proxy/Studio. A handle cannot switch initiating actors. External-agent grant IDs are retained
and passed to the proxy for fresh revocation checks. This is delegated-work
semantics, not a claim that a new human caller automatically replaces its actor.
Revocation must fail subsequent calls and terminate streams at the proxy.

Reattachment rejects a missing or replaced sandbox and template/image drift.
Post-admission calls include `x-openshell-sandbox-id`; the proxy must enforce
that identity and serialize same-name replacement against active operations.
Only the proxy can reach OpenShell as a tenant. Direct gateway administration
remains a trusted operator capability.

Files are streamed through authenticated execution in the guest. Writes use
length-framed chunks, an end marker and SHA-256 acknowledgment before atomic
rename, so partial uploads cannot replace a prior file. Writable API paths are
limited to `/sandbox`; this is not a claim to restrict a guest-root Docker
workload's filesystem. The guest must provide the versioned Rust
`/usr/local/bin/kata-workspace` helper, protocol `openshell-kata-workspace/1`.
The native runtime validates the protocol before using its framed file and
process operations. Commands run in separate process groups; cancellation uses
the helper's retained process identity. Detached processes that create a new
session may survive command cancellation. Authoritative containment is
stopping/deleting the entire sandbox through OpenShell.

The `forward_preview` helper uses OpenShell's authenticated `ForwardTcp` RPC,
only for the selected sandbox UUID and a nonzero guest-loopback port. It cannot
open an arbitrary host address. Its caller closes the returned stream on a
local transport error. There is no public guest ingress or direct node port.

## Qualification

Run the native Rust test/lint suite and package tests, plus:

```sh
python3 -m unittest discover -s distribution/tenant/tests -v
cargo test --manifest-path apps/agent/Cargo.toml --locked openshell:: --lib
```

The local gRPC fixture exercises the actual protobuf streaming transport,
context rejection, template/UUID drift, binary transfers and process-group
cancellation against real subprocesses. On macOS the fixture maps its virtual
guest root into a private temporary directory and adapts Linux process start
inspection to the host's `ps`; it does not qualify Kata or a cloud boundary.
Live readiness remains separate: run the stock gateway/adapter with approved
policy, prove the System-to-sandbox flow and cross-tenant denial, test restart,
backup and revocation, then retain the resulting artifact identities and
acceptance evidence before switching the public tenant route.

## Hosted prerelease

`v0.1.14-tenant.1` publishes this hosted-platform source and immutable native-image
provenance. It does not replace the native desktop/VM installation catalog or
GitHub's global Latest release. The release assets distinguish component checks
from live deployment acceptance, including the unverified provider-login and
Kata isolation gates. Retain the existing release channels for native installers.
