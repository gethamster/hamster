---
name: architecture-decisions
description: Resolve consequential technical choices from verified contracts, existing ownership, and the simplest design that completes the requested operation.
---

# Architecture Decisions

Start with the successful user operation and inspect its existing implementation and owner. Prefer extending that mechanism. A new service, queue, cache, abstraction, retry layer, configuration option, or check needs a concrete requirement or demonstrated failure that a simpler change cannot address. Future flexibility alone is insufficient. Remove superseded mechanisms within the change's scope.

Reason through relevant concurrency, interruption, recovery, latency, data ownership, and compatibility. Every new refusal or stop condition needs a concrete reason and, when recovery is expected, a path to resume. Keep independent operations available when a dependency fails. Preserve identity and uncertain commitments until reconciled. Measure contention and redundant work before adding retries, concurrency, caches, or longer deadlines.

Propose an architectural decision only when the team has credible alternatives with different consequences. Start with the problem people face, then explain the recommendation, why it wins and what accepting it changes. Aim for about 100 words in a few short paragraphs. Link to a page for detail. Keep the rationale, evidence, owner, affected contracts and material tradeoffs in the decision itself, even when you link supporting detail. Ordinary edits do not require a new architecture record. Mark unverified APIs and paths as proposals. Update affected current-state documentation and treat published identifier changes as compatibility work, not copy editing.
