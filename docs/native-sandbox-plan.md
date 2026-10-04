# Native System inside an existing sandbox

## Outcome and current scope

The native profile must start, code, build, preview, revise, accept, and release without a Docker executable, socket, daemon, image pull, or remote container builder. It is intended for a developer machine or an existing agent sandbox. The surrounding sandbox provides the trust boundary; native processes do not introduce a second container layer.

This candidate implements archive acquisition, private configuration, ordered initialization, and `install/start/status/stop` in the existing Rust CLI. It starts verified native executables as detached OS sessions and records their process identity; it introduces no supervisor or Docker fallback. The standalone `system native prepare/run` commands remain available for callers that already own process lifetime. Complete System qualification includes the real component artifacts and coding-to-preview journey; a partial dependency catalog reports `completeSystem: false`.

The existing Rust System CLI owns native artifact/configuration preparation and foreground process execution. The eventual qualified installation interface is `system install`, which defaults to native services. `system install docker` and `system install cloud` explicitly select the other profiles without a `--profile` flag. `system start`, `system status`, and `system stop` use the recorded installation profile; native installation must not silently fall back to Docker. The candidate routes fresh installations to native; existing installations retain their recorded runtime profile. The published distribution retains its existing behavior until this candidate qualifies and is released. Lifecycle integration must stay in the Rust installation engine. Bash is reserved for tiny Docker entrypoints; no new Python infrastructure runner is introduced. The existing native-agent Python package verifier/launcher remains its owning packaging utility.

The Docker and cloud profiles remain separate work. This profile must never fall back to either one.

## Runtime and acquisition

All artifacts carry exact source identity, archive byte count, SHA-256, operating system, and architecture. `distribution/native/profile.schema.json` describes artifacts, foreground services, explicit state directories, loopback ports, and declared environment inputs. `system native prepare/run` verifies/extracts supplied archives and executes one declared service. Decompression uses the existing host `gzip` tool; service execution uses Rust `Command::exec`, without a shell wrapper or supervisor. Native installation downloads the selected platform catalog and its declared archives through the authenticated GitHub CLI, or accepts an offline release directory. Standalone preparation consumes local archives. Access tokens never enter receipts. Secrets remain explicit environment/file inputs and are never copied into archive receipts.

Use a separate private installation directory for every sandbox. Services use absolute state paths and loopback origins derived from the profile's allocated ports. Project UUIDs, application IDs, authorization rules, database ownership, signing domains, and accepted-review semantics remain unchanged. Every port must be available in the outer sandbox; native subprocess execution has no per-process port namespace. Separate installations must choose separate ranges. Horde owns separate project worktrees and authoritative workflow state; Adam owns per-session skill/workspace directories.

| Component | Native acquisition and startup | Configuration and remaining qualification |
| --- | --- | --- |
| Studio | Existing System Studio archive contains Rust server and built web assets. Execute that server; use bundled migrations. The published 0.1.1 archive is macOS arm64, so it cannot serve as a Linux sandbox artifact. | Publish Linux artifacts through Studio's existing build. Preserve PostgreSQL URL, OIDC/session keys, organization identity, repository catalog, and native-agent routes. Bind loopback. |
| Discovery | Existing qualified native-agent package, pinned Adam SDK `a642f5ee561619ab6c04a79c8e020bdaffb02eb6`; execute its existing integrity/identity launcher with `ADAM_SANDBOX=process`. Adam's Runs service is a separate Rust binary. | Keep frozen snapshots and owning organization revision checks. Package Runs server and conversational service binaries for each supported host. Native package model configuration remains immutable. |
| Delivery | Horde native release binary plus the existing Go bridge and Rust helper binaries. Start Horde's owning daemon with a private data directory; start bridge/setup/exporter entrypoints separately. | Enroll only explicitly supplied accounts, configure native project runtimes and grants, register canonical workspaces, preserve repo-local committer defaults. Exclude Docker executor/tooling profiles. Helpers must replace container DNS names with allocated loopback origins. |
| Releases and registry | Releases Rust binary with its own SQLite state; the existing registry can run as a native process where OCI artifacts are needed by other profiles. | Native local workloads require the new process target described below. Registry is not needed for a binary/archive target and must not become a hidden runtime requirement. |
| Signals and ClickStack | Signals Go binary; ClickStack's app/API must be packaged with their required Node/Python assets and lockfiles, without its all-in-one image. | Preserve access controls, source catalogs, telemetry contracts, and dedicated ClickHouse. Verify upstream ClickStack's supported native build/start commands before claiming this app supported; package MongoDB only where configured. |
| WALGIT and RustFS | Owner-published WALGIT and RustFS host binaries; execute with explicit bind addresses, object-store endpoint and private data directories. | Preserve repository credentials, atomic Git operations, and object-store identities. A verified container image is not a native binary archive. Owners must qualify these binaries on Linux sandbox architectures. |
| PostgreSQL | Verified platform-specific upstream binary bundle with `initdb`, `postgres`, and client tools; initialize a fresh private cluster and execute `postgres`. | Preserve consumers' logical databases, credentials and migrations. Never replace an existing cluster or run `initdb` on nonempty data. Package shared libraries/locale requirements and confirm final TCP readiness. |
| ClickHouse | Verified upstream native binary/bundle; run its server with profile-owned data and configuration. | Keep Signals' dedicated database/permissions and loopback HTTP/native ports. Confirm sandbox kernel/filesystem/resource requirements. |
| MongoDB, if enabled | Verified upstream host package; start `mongod` with a private dbpath and loopback bind. | Required only by the chosen ClickStack composition. Qualify host architecture and supported libc; preserve auth and persistent state. |

Official upstream binary bundles may contain symlinks. The preparation tool deliberately accepts normalized regular-file archives, matching current System packages. Component packaging must normalize and verify those files rather than weakening extraction to follow arbitrary links. Native manifests must identify actual supplied bytes; there are no invented digest placeholders or implicit cross-platform installs.

## Supported execution and nested sandbox limits

Pinned Adam links `adam-sandbox-process` into `adam::serve`. The backend seeds skills, uses separate session/template directories, confines its file API with `cap-std`, scrubs child environments, and executes host subprocesses. It does not provide a process filesystem or port namespace. System's sandbox definition currently requests `deny-all`: macOS uses `sandbox-exec`; Linux requires working unprivileged user/network namespaces. If the outer sandbox forbids those, the profile must explicitly adopt the outer sandbox's enforced network boundary in a component change; it must not silently set `ADAM_SANDBOX_NETWORK_BEST_EFFORT=1`.

Qualified Horde `420f073bfaed7b66a927796717acc506930fcb72` supports native runtimes and Codex `workspace-write`, with network access only when configured. Command steps remain native processes. Nested Codex sandbox support must be qualified on the actual agent sandbox; a failure is not permission to enable the trusted-Docker exception.

AX/Substrate is a remote image-based gVisor provider, pinned AX `d8ed0fe38bceb7842d3c47817d53d16ccdfcb601`. It belongs to the cloud execution profile. Adam's Firecracker implementation needs Linux/KVM, guest resources and backend linkage. Neither is the dependency-free local path.

## Required component PRs: typed native artifacts

Current System `worker_publish` requires `tcp://sandbox-docker:2375`, builds with Docker and pushes an OCI image. Pinned Horde `src/run.rs` requires `registry/repository@sha256` for an artifact checkpoint. Adam's reconciliation validates the same OCI shape. Releases uses Compose or Cloud Build/Cloud Run. Its current “native preview” name describes Cloud Run, not a local process.

Introduce an additive artifact envelope across the owning repositories:

```json
{
  "kind": "native-archive",
  "digest": "sha256:<archive-content-sha256>",
  "bytes": 12345,
  "platform": {"os": "linux", "architecture": "arm64"},
  "entrypoint": ["bin/application"],
  "build_id": "<verified-build-id>",
  "source": {"commit": "<commit>", "tree": "<tree>", "recipe_digest": "<sha256>"}
}
```

The implementation uses raw regular-file tar archives, a 256 MiB limit, an
installation-owned digest-addressed artifact store, and executable platform
validation. Native checkpoints negotiate version 1 and use the separate
`horde-native-checkpoint-v1` signing domain. Existing OCI checkpoints retain
their original domain and bytes. Horde independently verifies archive bytes;
Releases verifies the signed source and preview binding before process launch.
The System publisher builds only the verified committed tree and checks the
live scoped admission lease around a fresh build. Cache probes never build.
Component changes are tracked in Horde #116/#117, Releases #13/#14, and Adam
#217; publication and the complete user journey remain qualification gates.

1. **Horde PR:** add the tagged artifact/checkpoint capability, native publisher receipt validation, and recipe-defined host build/check commands in committed worktrees. Preserve immutable review binding and replay identity. Existing OCI publication remains unchanged.
2. **Releases PR:** add a `native_process` target and verified archive-store adapter. Extract regular files, validate platform/content, allocate a loopback preview port, execute the declared entrypoint without a shell, retain owning PID/start identity, perform health/identity checks, and stop only owned processes. Keep immutable previews separate from accepted production directories. Promotion still requires signed acceptance and main-head verification.
3. **Adam PR:** negotiate native artifact support, reconcile the exact tagged checkpoint into Releases, expose preview identity without assuming an OCI string, and bind acceptance to that exact artifact. Preserve existing OIDC/project grants and stale-preview rejection.
4. **System integration PR:** select native build/publisher/process-target configuration, package verified component binaries and dependency bundles, and compose loopback/state inputs. Publish Linux bundles and run the complete journey before enabling native installation.

Root integration owns release order and version selection: qualify component producers and consumers, publish them through their existing destinations, then pin a single System native distribution. This PR does not bump versions, replace installed state, merge component work, or publish intermediate artifacts.

## Acceptance

Preparation rejects mismatched host OS/architecture, corrupt/truncated archives, unsafe entries and modified extracted files before process execution. Launches use only declared credentials and service environment, run outside the checkout, and preserve existing data. Starting an agent or Horde proves only that component's startup.

Complete native qualification requires an actual Linux agent sandbox with no Docker executable/socket/daemon and no reachable remote builder: start every configured dependency; sign in to Studio; execute a real agent conversation and coding Run; run committed checks; build the native artifact; obtain a real immutable review; serve the exact artifact as a loopback preview; revise it; accept through the product; release the verified revision; observe a finding and repair. Repeat restart/replay/stale-approval/cross-organization checks against those same bytes. Any unavailable upstream contract or native dependency remains an explicit blocker. Endpoint health alone cannot complete this gate.
