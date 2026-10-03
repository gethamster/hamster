---
name: skill-routine-authoring
description: Author or revise a reusable skill or bounded routine with clear triggers, ownership, recovery, activation, and cancellation.
---

# Skill Routine Authoring

For a skill, define the real recurring task and a discriminating description. Include only necessary inputs, decision rules, non-obvious constraints, meaningful verification, bounded recovery, and a stopping condition. Keep optional methods separate from mandatory policy. A skill describes a procedure and does not add tools, permissions, or authority.

For a routine, define its objective, scope, trigger or cadence, continuation bounds, evidence of progress or achievement, input requirements, and cancellation. Specify behavior for permission denial, stale inputs, unchanged state, and required human input. Durable continuation stores returned handles and confirmed outcomes rather than replaying prose as actions.

Read and revise an existing record when possible. Separate authoring from activation: a saved skill or routine is not enabled or running until the runtime confirms that state. Do not infer activation from an accepted draft. Use exact returned record references and preserve audience restrictions on source evidence.
