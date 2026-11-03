# Local Walgit delivery and release agents

## Summary

Build the first version in `oss-system`, with focused GitHub interoperability changes in `oss-releases`. Adam remains the underlying harness.

Delivery agents will work on persistent Walgit branches. A separate release agent will build a requested checkpoint incrementally and publish native archives to local artifact storage.

This phase ends at verified local artifacts: no production deployment, repository push, PR, or remote release.

## Implementation

### Walgit-backed delivery

- Persist a project repository binding and a stable branch for each delivery thread. Configure Walgit as `origin`; retain GitHub separately as the optional upstream.
- Support new repositories and importing an authorized GitHub repository, preserving commit history. Repository creation and initial seeding run through trusted System operations.
- Prepare `/sandbox/app` from that binding instead of always copying the bundled sample app. Resume the same branch and workspace across coding sessions and sandbox restarts.
- Update delivery instructions to make small commits at completed checkpoints and push them to Walgit. Use the project’s actual checks instead of the current hardcoded `node --test`.
- Scope credentials and Git permissions to the assigned repository and thread branch. Preserve protected main-branch behavior.

### Optional GitHub publication

- Separate GitHub import from export; importing must never enable publication implicitly.
- Default to publication on explicit request. Persist an optional project preference to publish successful release commits automatically.
- Explicit publication identifies the branch or commit and destination. Preserve history, refuse force-pushes, and report divergence without disrupting internal delivery.
- Extend the existing synchronization records and retry machinery rather than introducing another GitHub publisher. Recheck publication permission before executing queued work.

### Separate release agent

- Add a release-agent definition with its own thread-bound execution environment, using the existing System lifecycle and authorization mechanisms.
- Expose request, inspect, and cancel operations through native team tools. The delivery agent requests builds at checkpoints; commits alone do not trigger builds.
- Resolve the requested branch’s latest commit once at admission. Persist the commit, tree, accepted scope revision, recipe identity, platform, and stable operation ID.
- Build in a separate checkout. Retain toolchain and dependency caches across requests, isolate final outputs, and serialize builds sharing mutable cache state.
- Run the configured native build recipe and required checks. Return diagnostics to delivery for repairs; the release agent receives no source-push authority.
- Retrying an operation returns or reconciles the original build. A newer branch head requires a new build request.

### Native artifact publication

- Produce the existing native archive descriptor: digest, size, platform, entrypoint, build ID, and source commit/tree/recipe digest.
- Transfer archives through a trusted System publisher into the installation-configured Releases artifact store. Verify bytes and publish atomically under the content digest.
- Persist a native build receipt and expose its artifact reference and verification results to the thread. Keep signing credentials outside agent workloads.
- Do not manufacture legacy Horde Runs or route native receipts through the old delivery bridge. Preview, acceptance, and deployment integration remain outside this artifact-only phase.

## Validation

- Import a repository, make two incremental thread commits, and confirm Walgit receives them while the upstream remains unchanged.
- Restart delivery and release environments and verify branch identity, pending operations, and reusable caches survive.
- Build two successive native revisions; record cold and warm timings plus evidence of dependency/cache reuse.
- Advance the branch during a build and verify the result still identifies the originally admitted commit.
- Exercise failed checks, cancellation, lost responses, duplicate requests, and interrupted artifact transfer.
- Reject cross-project access, unauthorized GitHub publication, unsafe archives, digest mismatches, and unsupported platforms.
- Verify a local native executable from the published archive. Test GitHub export against local fixtures without changing a real GitHub repository.
- Run affected System and Releases checks, then the complete local thread-to-artifact smoke test.

## Defaults and Boundaries

- One repository per project and one persistent branch per delivery thread for this first version.
- Builds run only when requested; native artifacts only.
- Destinations come from trusted installation configuration.
- Preserve current model/provider selections and existing local state.
- Keep changes local and update the owning runtime documentation. Do not overwrite the existing untracked delivery-plan document.
