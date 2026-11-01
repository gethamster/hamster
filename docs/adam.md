# Adam runtime and retained Runs deployment

Adam is the SDK linked into the native System application. Discovery and Delivery
run from one `system-agent` executable with distinct prepared bindings. See the
[application guide](../apps/agent/README.md), [native package contract](../apps/agent/docs/native-package.md),
and [OpenShell deployment profile](deployment-profiles.md) for the current path.
Studio owns sign-in, shared workspace state, permissions, and human decisions.

## Retained cluster pair

`system cluster discovery` still operates the older Adam conversation/Run-sidecar
composition. It is not a prerequisite to run the native System application.
Only use that interface with its matching recorded stack, image locks, environment
Secrets, tenant/project grants, and existing state. The code rejects unsupported
capability combinations; changing a URL or installing a new SDK does not migrate
an existing sidecar's schema, identity, or operation history.

The pair can call the [retained project bridge](../delivery/README.md). Its
`ADAM_RUNS_HORDE_BRIDGE_URL`, `ADAM_RUNS_HORDE_PROJECT_TOKENS_JSON`, and
`ADAM_RUNS_PROJECT_REPOSITORIES_JSON` settings belong to that contract, not the
native System agent. Preserve exact configured repository scope, private
transport, credentials, and opaque request IDs until existing work is reconciled.
Do not use current native deployment instructions to reconstruct an old pair.

A healthy service, valid render, or model metadata response does not prove a
browser conversation. Qualify sign-in, real model reply, reload, sign-out,
unauthorized scope denial, and original-session recovery against the selected
artifact and installation. Keep credentials and transcripts outside Git.
