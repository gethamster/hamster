# Deployment profiles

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
