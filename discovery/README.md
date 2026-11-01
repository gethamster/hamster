# Discovery deployment resources

Current Discovery is a role of the native `system-agent` application, executed
through Adam in an OpenShell team workspace. Studio owns the shared workspace,
identity, permissions, and human decisions. See the [native application](../apps/agent/README.md)
and [deployment profiles](../docs/deployment-profiles.md).

## Retained composition

This directory also retains deployment inputs for the older Adam conversation
host and Runs sidecar: `compose/services.json`, `compose/studio-candidate.json`,
and the corresponding Helm resources. They still serve recorded installation
profiles; they are not the native System runtime. Preserve existing service,
volume, identity, and request bindings when maintaining those profiles.

`helm/studio.yaml` configures the optional Studio application in that retained
cluster composition. The [cloud profile](../distribution/cloud/README.md)
describes its private endpoints and Secrets. A chart render or healthy ingress
does not qualify sign-in, native execution, tenant isolation, or delivery.

The source is assembled through `distribution`; edit the owning inputs rather
than exported copies. Keep state and credentials private, use the selected
profile's exact artifacts, and verify its actual user journey independently.
