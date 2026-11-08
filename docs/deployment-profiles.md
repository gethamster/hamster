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

Delivery threads download dependencies their project snapshot does not cache, and
a `next/font/google` build downloads its fonts, so a ceiling for thread sandboxes
also admits every host of the thread policy's read-only rules
(`apps/studio/server/examples/thread-minion/policy.yaml`): the package registries
and toolchain downloads, and `fonts.googleapis.com` and `fonts.gstatic.com`, each
on port 443. The process-scoped thread policy limits them to the named toolchain
binaries with read-only access; a VM-wide TCP policy cannot inspect methods, so
there only the uncredentialed hosts bound it.

The limit is 256 authored endpoints and 128 KiB. Canonical identity is SHA-256
of compact JSON in `version,tcp_allow` order, with endpoints in `host,port`
order, lowercase DNS names, and sorted, deduplicated host/port pairs. This
semantic identity is separate from the gateway's serialized native policy hash.

With this profile configured, workspace enrollment adds the registered policy
principal as Workspace Admin. The runtime and optional sandbox owner remain
Workspace Users. Each member key is the compact JSON pair `[issuer, subject]`.
The access proxy uses the policy principal only for validated, System-authorized
network updates within the operator's ceiling. Other sandbox RPCs retain the
caller's original principal. Enrollment and adoption require the exact configured
membership set, and snapshot evidence includes every principal and its actual
role. Without the profile, no policy administrator is added.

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

The `system` CLI owns artifact verification, installation state, and lifecycle
operations. Its native and cloud selectors choose recorded packaging. The Docker
selector no longer installs or updates; an existing Docker installation stays on
its current release and is told to reinstall natively.
they do not transfer service authority or make all installed versions equivalent.
Use [installation](install.md) for the supported command and upgrade contract.

The current execution design is Studio plus the single native System application
in OpenShell, with separate sandbox access, preview, and model-broker boundaries.
Discovery and Delivery retain separate prepared bindings and compiler outputs.
The portable complete-system installer no longer ships the older Discovery,
Run/Delivery, and bridge services or the Codex CLI: releases after v0.1.37 drop
them from native and host-Docker catalogs, and updates retire them from existing
installations. Current deployments use
explicit host or tenant catalogs; preserve their exact resources and request
identities. Do not infer service topology from the runtime profile name.

Each selected platform and runtime requires its own artifact, installation, state
recovery, authorization, network, model, and full delivery qualification. Source
checks, a rendered chart, or a successful service start do not prove those gates.
See [cloud boundaries](cloud-deployment-plan.md) and [readiness](readiness.md).
