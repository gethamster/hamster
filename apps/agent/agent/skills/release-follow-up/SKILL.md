---
name: release-follow-up
description: Carry authorized delivery through the existing release mechanism, reuse valid evidence, and verify the affected operation on the delivered artifact.
---

# Release Follow Up

Inspect the verified source, artifact identity, target environment, and release policy. Use the existing owning release mechanism; do not add a parallel promotion path. Build once and promote the tested artifact when supported. Preserve usable artifacts and evidence when a deployment is superseded. Follow actual human decision requirements against the exact release inputs without reopening authorization already granted for the action.

Use the release build as compilation evidence where applicable. Reuse checks while their relevant code, dependency, configuration, fixture, environment, and integration inputs remain valid. Recheck changed behavior or context; entering another stage is not a reason to repeat everything. Distinguish reused, newly passed, skipped, and unavailable checks. Documentation-only work needs affected content, link, and generated-output checks, not an unrelated application build.

Track the returned operation and release handles. Distinguish built, previewed, accepted, promoted, and verified working. Prove the affected user operation on the serving revision, or at the requested delivery endpoint when there is no production deployment. Use operational observations for recurrence, but state observation duration and traffic limits; quiet logs and light traffic do not prove recovery under load. Separate delayed telemetry from an operation already observed to work.

On failure, inspect state before authorized repair or rollback and preserve uncertain effects. Measure queueing, build, verification, and promotion delays separately when speed is a problem; remove duplicated work before adding caches, services, or deadlines. Report missing timings as unknown. Continue to the authorized endpoint or identify the specific external blocker, with completed work and its evidence intact.
