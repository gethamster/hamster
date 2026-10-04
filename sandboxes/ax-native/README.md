# Native-agent AX sandbox

System's Rust `system-ax-sandbox` binary runs inside an isolated AX/Substrate
actor. The native agent implements the Adam SDK's sandbox traits using the
pinned AX gRPC API and the private actor router. Cloud application pods do not
mount a host Docker socket.

Build the Linux binary from `apps/agent` with the locked dependency graph, then
provide its verified artifact directory as Docker's `ax-native-actor` named
context. That directory contains `bin/system-ax-sandbox`. The Dockerfile pins the
same Debian base as the local SDK sandbox, retains its shell/Git/Python tooling,
and adds the actor server. Publish the resulting image and configure only its
immutable repository digest; a mutable tag is rejected.

Build the native package with `scripts/native_package.py build --sandbox-backend
ax` plus its real model execution settings. The compiled backend participates
in the SDK source graph and actual native deployment identity. The launcher
freezes that backend setting. The `process` backend explicitly selects the SDK host subprocess implementation
for a native installation; it provides a scratch filesystem jail and fail-closed
OS network restrictions, with lower isolation than AX. Existing packages without
a backend field retain their original SDK selection semantics. An AX package is a new authored deployment; retained sessions
need the existing explicit compatibility mechanism and compatible sandbox
state. Never substitute an old deployment hash.

The environment requires `SYSTEM_AGENT_AX_REVISION` equal to
`d8ed0fe38bceb7842d3c47817d53d16ccdfcb601`, explicit API/router origins,
`SYSTEM_AGENT_AX_ATESPACE`, `SYSTEM_AGENT_AX_IMAGE`, and a private
`SYSTEM_AGENT_AX_TOKEN_SECRET` of at least 32 bytes. Management URLs must use
HTTPS or authenticated loopback tunnels. Native persistent state holds immutable
seed templates; each actor has its own persistent workspace and deny-all egress
gateway. Ownership and exact specs are checked before reattachment or deletion.
Only a token hash enters the AX Task spec. Anonymous health endpoints expose no
session data; commands and files require the derived per-actor bearer.

The current System authored template has no bootstrap hook. Unsupported hooks
fail explicitly. Files are bounded to 64 MiB and each process output stream to
2 MiB; overflow reports an error. Cancellation and timeouts kill the owned
process group. The SDK releases completed process/output memory and retains a small durable
operation digest; retired IDs cannot execute again. Repeated process IDs cannot execute changed commands, and template
initialization can resume after interruption.

Local SDK/actor integration tests exercise commands, stdin, files, timeouts,
authentication, deny-all policy, and duplicate operations. These tests do not
establish a live AX canary. Cloud qualification must prove pinned actor scheduling,
suspend/resume, native session recovery, and tenant isolation on the selected
private cluster before production readiness changes.
