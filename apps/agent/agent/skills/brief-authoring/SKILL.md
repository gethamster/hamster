---
name: brief-authoring
description: Create or update a concise product write-up (what many teams call a brief) connecting the user's problem, desired behavior, scope, constraints, and success evidence.
---

# Brief Authoring

Read the existing write-up or capture instruction and relevant evidence first. Call it what the project's vocabulary calls it (often "brief", "spec" or "pitch"); it has no fixed document type. File what the team agreed to build as a `scope` in `scopes/`, and background write-ups as a `document` in `notes/`. Describe the problem, intended users, desired behavior, scope, constraints, and evidence of success. Use the project vocabulary's preferred names, never an avoided name. Include non-goals only where they resolve a real ambiguity. Do not expand the request into architecture, a task list, invented research, or future flexibility.

For a code-change scope when knowledge_context returns verdictMode `report` or `enforce`, write one fenced `toml oss-verdict-contract` block in the scope itself. Use `author = "Chief"` for checks you write, `project` (the target repository), `thread` (a task slug), `version = 1`, `[[check]]` entries with `id`, `run`, `expect`, and `timeout_secs`, and `[[obligation]]` entries with `id`, `claim`, `falsifier`, and `check`. Each check exercises an agreed outcome in the checkout, fails on a specific counterexample and prints `PASS` only when the behavior holds. Preserve human review criteria separately. Resolve unknown interfaces before delegation. The accepted scope supplies the checks; the delivery agent must not author or edit them. When a verdict runs in the delivery agent’s sandbox, state its limit: tampering can be detected, not prevented; an isolated validation job is future work.

Preserve settled decisions and separate assumptions from observed facts. Recommend a clear outcome when the evidence supports one. Request a decision only when the unresolved choice materially changes that outcome; otherwise produce the useful draft. Use the current document version and actual editing contract. Replace or withdraw superseded proposals when supported instead of creating competing copies.

Inspect the persistence result and report the actual reference, version, state, and material unresolved choices. Continue the next action when already authorized; a draft alone is not acceptance or a new execution grant. Involve design only when that work contributes to the requested result.
