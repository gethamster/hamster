# Release readiness

Qualification applies to an exact source revision, artifact set, installation profile, and tenant. Record the evidence alongside the selected release; an old local success or a healthy process does not certify another deployment.

The owning checks should demonstrate the affected user journey:

- A tenant can sign in and access only its authorized workspace, threads, and documents.
- Discovery and delivery use their distinct definitions and permissions in the shared `system-agent` runtime.
- Thread delivery uses its prepared OpenShell binding; stale bindings and unauthorized cross-tenant requests fail closed.
- Committed source is validated before a preview or deployment uses its artifact.
- Acceptance identifies the exact reviewed source, artifact, and destination.
- A failed request, restart, or lost response can be reconciled without duplicating work or losing its identity.
- Runtime observation verifies the deployed artifact and reports the actual result.

Use the repository's existing component checks and relevant installation smoke tests. State which capabilities were exercised and which remain unverified. Do not turn source publication or process readiness into a claim of end-to-end qualification.

The [installation guide](install.md), [deployment profiles](deployment-profiles.md), [agent integration contract](agent-integrations.md), and [release guide](releases.md) describe the supported inputs and ownership boundaries. Operator configuration and private qualification receipts remain outside this repository.
