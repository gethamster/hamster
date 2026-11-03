# Thread delivery and preview plan for oss-system

## Goal and ownership

Let a delivery agent carry a thread from source changes through validation, preview, and deployment. The agent can execute everything in its own OpenShell sandbox or delegate execution to one optional **Build and Run agent** on higher-CPU capacity.

Use the existing frequent-commit workflow. Each thread has a Walgit branch, and build requests identify an exact commit on that branch.

| Responsibility | Delivery agent | Build and Run agent |
|---|---:|---:|
| Change source and fix failures | Yes | No |
| Commit and push to Walgit | Yes | No |
| Build and test | Yes | Yes |
| Start, update, inspect, and stop previews | Yes | Yes |
| Deploy and roll back | Yes | No |

Enforce these permissions in System’s authorization, agent tools, filesystem access, and credentials. The Build and Run agent reports failures to the delivery agent, which commits corrections and requests another execution.

## Source, storage, and artifacts

### Walgit owns source persistence

The delivery agent works on the thread’s branch and commits changes before requesting a delegated build or publishing validation results.

Each build request records the repository, branch, exact commit, requested operation, and target platform. The execution sandbox fetches that commit and checks it out before invoking Dagger. Reuse existing clones and Git objects where possible.

For projects spanning multiple repositories, record the exact commit of each repository.

The branch may advance while a build runs. Preserve the completed result against its original commit; never silently substitute the latest branch head. Preview and deployment operations select an explicit result.

Delivery agents may run local checks before committing, but publishable build, preview, and deployment records must identify committed source.

### S3 holds shared build data

Keep the existing S3-backed `/thread/<threadId>` mount for reports, execution records, and artifact references. Git working copies use sandbox-local storage; no additional S3 source-snapshot mechanism is required.

Share dependencies, reusable binaries, assets, and container layers at project scope. Each execution writes its own output directory. Shared cache entries have one publisher while being populated and become read-only when complete.

A runnable manifest identifies the exact artifacts, service configuration, ports, health checks, and resource requirements for an application. It references shared artifacts rather than copying a complete application into every thread.

Dagger manages its disposable execution cache on bounded local storage. Each engine exclusively owns its state directory. System retains artifacts referenced by active previews, deployments, or explicitly retained versions; unreferenced outputs and acceleration caches can expire.

Use the existing S3 exposure. Do not add a new filesystem product or metadata database.

## Implementation sequence

### 1. Add thread-scoped execution records

Extend Studio’s existing thread and sandbox bindings with operations to:

- Start, inspect, and cancel a build or test execution.
- Start, update, inspect, and stop a preview.
- Deploy, inspect, and roll back a selected artifact, restricted to delivery agents.

Record the requesting role, repository commits, recipe, sandbox identity, status, reports, and artifact references. Use stable operation IDs so retries recover an existing operation after a lost response.

Build and Run assignments remain part of the delivery thread and receive its relevant requirements and acceptance criteria. They do not create another delivery thread.

### 2. Prepare OpenShell build environments

Package matching, pinned Dagger CLI and engine versions with the required runtime dependencies. Run the engine inside the OpenShell boundary and validate Docker-in-Docker on the actual guest profile.

Provide the execution sandbox with:

- Read access to the assigned Walgit repositories.
- The exact committed source and pipeline recipe.
- Scoped access to shared dependencies and artifact storage.
- Private compilation scratch and engine state.
- Approved network access for dependency acquisition.

The Build and Run agent receives no Git push or deployment credentials.

Use a bounded pool of reusable high-CPU OpenShell sandboxes. Start compute for assigned work, retain useful cache storage when compute stops, and reuse environments within the authorized project boundary. Apply the configured concurrency and aggregate cache limits.

### 3. Enable the delivery agent’s complete workflow

Update the delivery agent’s instructions and capabilities so it can edit source, commit to Walgit, execute Dagger, inspect failures, fix code, and deploy. Coding-session delegation remains optional.

Return streamed output, exit status, retained logs, test results, and artifact references to the requesting agent. Supervise Dagger operations separately from individual model turns.

Deployment uses an explicit validated artifact and destination through System’s authorized deployment operation. Reuse the built artifact; do not rebuild during deployment. Preserve existing authorization and approval requirements.

### 4. Build and update previews incrementally

Define each application’s service graph and runnable manifest.

For oss-system’s approximately 18 small services:

1. Determine which services are affected by the committed change.
2. Build those services and any affected dependents.
3. Reuse unchanged service artifacts.
4. Replace affected running services.
5. Run fresh health and integration checks.
6. Update the preview’s manifest and status.

Support heavier applications through Docker-in-Docker and shared image layers under the same execution contract.

Extend the preview service to authorize the current thread/sandbox binding and return a URL directly to the agent. Support HTTP, SSE, WebSockets, and isolated application cookies without forwarding platform credentials into the application.

Keep preview processes and their Dagger sessions alive independently of agent turns. Use a configurable one-hour idle timeout initially, refreshed by authorized preview access or explicit continuation. Explicit stop, expiry, or revocation closes access.

Release high-CPU capacity after compilation when a smaller runtime profile can host the preview. Switch the URL only after the destination is healthy.

### 5. Add optional Build and Run delegation

Reuse the direct execution operations for the optional agent.

The delivery agent commits and submits the branch plus exact commit. The Build and Run agent checks out that revision, builds, tests, and starts or updates the preview. It returns diagnostics, artifact references, and the URL.

When execution fails, the delivery agent makes the correction and commits again. The Build and Run agent never publishes source modifications or performs deployment.

## Validation and rollout

Qualify direct execution first, then enable delegation using the same contracts.

Acceptance must demonstrate:

- A committed thread change builds without an external CI trigger.
- An intentional failure produces useful diagnostics; the delivery agent fixes it, commits, and successfully retries.
- A branch advancing during execution does not change the source being built.
- Two sandboxes reuse dependencies and artifacts without altering each other’s source or outputs.
- An independent service change rebuilds and replaces only that service; shared dependency changes include affected consumers.
- A working preview supports feedback and revision, and the delivery agent deploys the exact validated artifacts.
- The Build and Run agent cannot push source changes or deploy.
- A heavier Docker application reuses shared layers and operates within its declared resources.
- Cancellation, lost responses, restart, storage interruption, stale results, and preview revocation produce accurate, recoverable states.

Measure sandbox startup, cold and warm builds, small-change rebuilds, preview readiness, storage growth, and time to usable feedback. Adjust capacity from those measurements rather than allocating large caches by default.

Roll out storage permissions and sandbox support first, followed by System operations and compatible agent packages. Enable one project’s direct workflow before delegation. Preserve thread branches, deployment artifacts, and existing running instances during rollback.
