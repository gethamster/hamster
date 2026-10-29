# Deployment profiles

## OpenShell guest compatibility and qualification

The tenant-scoped `system-openshell` sandbox backend uses the Rust
`/usr/local/bin/kata-workspace` guest executable for process control and file
operations. It requires `protocol` to return exactly
`openshell-kata-workspace/1` followed by a newline before starting user work.
Missing or incompatible helpers fail explicitly; there is no Python fallback.
The version exchange checks API compatibility, while the adapter's external VM
and network controls establish isolation.

The helper preserves argument vectors, binary stdin/stdout, exit status and
owned process cancellation. File operations remain confined to `/sandbox` and
use bounded, hash-checked atomic writes. The immutable guest image installed by
the operator must include this helper for both local and hosted launchers.

Normal tests check the outgoing command contract and reject incompatible
helpers. The real Linux helper fixture is an explicit integration gate using
`SYSTEM_TEST_KATA_WORKSPACE_BINARY`. The separate ignored live product-backend
test uses the production access service and actual OpenShell/Kata:

```sh
cargo test --manifest-path apps/agent/Cargo.toml --locked --lib \
  openshell::tests::live_tests::live_system_backend_uses_real_gateway_and_kata \
  -- --ignored --exact --nocapture --test-threads=1
```

Supply the ordinary `SYSTEM_AGENT_OPENSHELL_*` configuration and private
`SYSTEM_AGENT_STATE_DIR`, plus `SYSTEM_TEST_OPENSHELL_SESSION_OPTIONS` containing
the authenticated identity and `deny-all` network policy. Keep credentials in
private environment files; the test emits only nonsecret check results. It
exercises seed files, command streams, cancellation, offline Docker/Compose,
preview, stop/start persistence and deletion. An ignored test or a fake gRPC
fixture does not establish that this live gate passed.

### Explicit public TCP sandbox networking

OpenShell sessions default to `deny-all`. Dependency downloads require the
operator to mount the same bounded JSON profile into sandbox-access and the
native agent, set access configuration `network_profile_file` and native
`SYSTEM_AGENT_OPENSHELL_NETWORK_PROFILE_FILE` to those absolute paths, and use
the qualified OpenShell/Kata network broker profile. Both services read their
profile once at startup. A profile contains exact DNS names and TCP ports:

```json
{"version":1,"tcp_allow":[{"host":"registry.npmjs.org","port":443}]}
```

The limit is 256 authored endpoints and 128 KiB. Canonical identity is SHA-256
of compact JSON in `version,tcp_allow` order, with endpoints in `host,port`
order, lowercase DNS names, and sorted, deduplicated host/port pairs. This
semantic identity is separate from the gateway's serialized native policy hash.

With this profile configured, workspace enrollment adds the separate
`tenant:<tenant_id>:network-policy` principal as Workspace Admin in that tenant's
workspace. The ordinary `tenant:<tenant_id>` principal remains Workspace User.
The access proxy uses the broker principal with only `config:write` for validated,
Foundry-authorized network updates, because the stock gateway requires both that
scope and the Admin role. Other sandbox RPCs keep ordinary tenant authority.
Enrollment and adoption require the exact configured membership set, and snapshot
evidence includes both subjects and their actual roles. Without the profile, the
expected set contains only the tenant User.

Operator opt-in makes the authenticated session hook explicitly select
`networkPolicy: "managed-public-tcp-v1"` and `networkProfileSha256`. An explicit
caller `deny-all` remains empty even when this profile is configured. Callers may
instead select an SDK `{"allow":{"registry.npmjs.org":[{}]}}` policy; this
selects only that host's operator-approved ports. Wildcards, literal IPs,
`allow-all`, header transforms, credentials, and process or filesystem claims
are rejected. Native policy uses the VM-wide `/**` selector and uninspected TCP
with TLS skip; HTTPS remains encrypted end to end.

The original requested capability is immutable for that sandbox generation.
Later SDK changes may select subsets of it or deny all; they cannot add an
initially excluded host or port. Access independently verifies the operator
ceiling and original create-time policy on each update. Saved state pins the
operator profile, original intent, current policy, and their semantic digests.
Adoption and execution require the exact full loaded policy revision and active
version. An unconfirmed update disables further execution and triggers a bounded,
UUID-pinned stop, including when the calling future is cancelled.

The broker additionally enforces public address resolution, infrastructure
exclusions, network isolation, stream revocation and its authorization lease.
This profile requires effective policy source `SANDBOX`; operators must clear a
gateway global policy before enabling it. A healthy access proxy or mocked gRPC
test does not qualify this runtime. Hosted qualification must prove actual
dependency downloads and Docker builds plus denied destinations and active
revocation on the deployed immutable artifacts.

## Distribution profiles

System has one product architecture and three deployment profiles. Studio,
Discovery, Delivery, Releases, and Signals keep the same APIs, credentials,
state ownership, and signed review decisions in each profile. Foundations and
Sandboxes supply the storage and execution facilities appropriate to that
environment. A module is a product responsibility; it need not be a container.

Each profile has its own implementation plan and PR. The first PR establishes
its executable deployment inputs and records the remaining qualification work.
An available configuration is not evidence that a complete installation or
delivery journey has passed.

| Profile | Packaging and execution | Implementation plan |
| --- | --- | --- |
| Local Docker | Five application containers, WALGIT with RustFS, PostgreSQL, and ClickHouse; optional MongoDB makes nine. Helpers run inside their owning application container. Temporary jobs and previews use the host Docker engine. | [Local Docker](local-docker-plan.md) |
| Native sandbox | The real service binaries and databases run as native processes inside one sandbox. Neither service startup nor project build and preview requires a Docker daemon. | [Native plan and candidate, PR #199](https://github.com/gethamster/system/pull/199) |
| Cloud | Private Kubernetes services, isolated AX workers, GCS-backed WALGIT, a managed registry and database, and Cloud Build/Cloud Run target adapters. | [Cloud plan and candidate, PR #200](https://github.com/gethamster/system/pull/200) |

The 0.1.2 distribution provides native services by default on Apple Silicon
macOS and Linux ARM64, with the reduced Docker composition as an explicit
alternative. Existing release locks retain their recorded composition and
lifecycle commands use the installed profile. Published platform catalogs must
pass their artifact, installation, and real delivery gates; the installer must
not silently fall back to another runtime.

Cloud production remains blocked on destination-policy enforcement in the
upstream AX/Substrate egress path. Authentication at the gateway and a healthy
Kubernetes rollout do not enforce that policy. Cloud configuration remains
available for qualification; it is not a qualified production installation.

The existing Rust `system` CLI owns all three profiles: artifact acquisition and
verification, configuration, state paths, and install/start/status/stop behavior.
Bash is limited to thin container entrypoints that start their owning module's
processes and forward signals. New installation machinery belongs in the Rust
package, not a parallel Python runner. This does not change the implementation
languages of the upstream services or existing packaging and test utilities.

The 0.1.2 interface defaults to native services:

```sh
system install          # Native services
system install docker   # Local Docker composition
system install cloud    # Cloud deployment
system start
system status
system stop
```

Profile selection is positional; no `--profile` flag is required. Lifecycle
commands read the recorded profile from installation state. The installer must
not silently fall back from native to Docker. Published 0.1.1 retains its Docker
behavior; 0.1.2 packages the native default and explicit selectors with verified
artifacts. Each profile documents its qualification gates separately.

The native plan follows the useful parts of
[Supabase's native runtime](https://supabase.com/docs/guides/local-development/docker-and-native-runtimes):
verified platform-specific service archives, a reusable download cache, and an
explicit runtime choice. Supabase describes that runtime as experimental and
continues to support Docker and Podman. System's native profile uses signed
platform-specific archives and process previews. Docker and cloud use immutable
OCI images through their existing target adapters.

## Delivery sequence

1. Review the three plans and their independently scoped PRs. Keep normal
   checks and repository protections; do not combine the profiles into a single
   installation rewrite.
2. Qualify the reduced Docker profile first, including helper failure handling,
   host workspace mounts, registry transport, Studio sign-in, and a real signed
   preview and release. Publish its qualified distribution and upgrade an
   installation using its existing state and actual native identity compatibility.
3. Complete the native artifact, process-preview, and sandbox policy work in the
   owning components. Package the complete services for each declared platform,
   then run the full journey in a sandbox with no Docker available.
4. Qualify cloud service and worker integration against explicit infrastructure
   identities. Follow [readiness](readiness.md) before a production installation;
   rendered Kubernetes resources and healthy pods do not establish a tenant
   canary.

The integration owner controls shared catalogs, versions, release manifests,
and installation changes. Profile workers own their deployment inputs and
targeted checks. Component-owned protocol changes remain in their owning
repositories and are pinned only after their artifacts are verified.
