---
name: architecture-decisions
description: Design technical boundaries and record consequential decisions from verified contracts and repository evidence.
---

# Architecture Decisions

Begin with the product outcome and current verified contracts. Identify component ownership, actor and audience flow, data lifecycle, integration boundaries, failure modes, recovery, compatibility, and migration needs. Mark proposed APIs and paths as proposals until verified.

For a consequential choice, compare credible alternatives against the actual constraints. Record the decision, rationale, evidence, tradeoffs, owner, affected artifacts, unresolved risks, and conditions for revisiting it. Keep the design no broader than the outcome requires. Do not import a legacy architecture because a previous product used it.

Persist decisions or design changes through the authorized native tool and use its returned version and state. A recorded decision is neither execution permission nor artifact acceptance. If an input-bound human decision is needed, present the concrete alternatives and preserve the returned decision handle; do not simulate its response.
