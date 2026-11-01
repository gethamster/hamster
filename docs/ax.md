# Retained AX backend

The native System design uses OpenShell. The agent source also retains an
explicit `ax` sandbox backend and `system-ax-sandbox` actor for installations
that select that backend. It is not a required Horde worker tier for the
OpenShell runtime. See the [current deployment profile](deployment-profiles.md).

An existing AX installation must retain its own controller/worker identities,
private mTLS configuration, sandbox state, and qualified artifacts. The retained
cluster composition can contain a Horde bridge and its AX workers; changing
native System packages does not migrate those Runs or authorize their reuse.

Do not treat earlier fleet canaries as qualification of a new image or runtime.
Before admitting work, verify the actual backend's isolation, authenticated
readiness, process/file operations, persistence, cancellation, network policy,
and revocation. A healthy listener does not establish these properties.
