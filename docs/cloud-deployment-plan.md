# Cloud deployment boundaries

The current System execution design uses Studio for workspace authority and a
native `system-agent` runtime in OpenShell environments. The scoped sandbox
access service, preview service, and model broker have independent credentials
and responsibilities. Releases verifies promotion; Signals records findings.
See [deployment profiles](deployment-profiles.md) and [authorization](authorization.md).

Cloud configuration and a successful Kubernetes render do not establish a
qualified production installation. Select immutable artifacts, use explicit
cloud projects and cluster contexts, and prove tenant isolation, egress policy,
revocation, state persistence, model execution, and the complete user journey.
Google Cloud operations use CLI tools only.

## Retained cluster composition

The existing `system cluster` and cloud installation engine can still render
and operate recorded component workloads, including older Adam Runs and Horde
bridge/AX resources. Those resources describe the retained deployment contract;
they are not a requirement to add Horde to the native System runtime. Preserve
their exact service, volume, project, and signed-operation identities while
reconciling an existing installation. Do not substitute OpenShell endpoints for
those APIs or transfer their unfinished work by renaming configuration.

`system cluster <render|preflight|install|status>` uses explicit stack and image
inputs. A selected deployment must retain private service boundaries, scoped
identities, and persistent data. The [readiness requirements](readiness.md)
remain separate from source and artifact validation.
