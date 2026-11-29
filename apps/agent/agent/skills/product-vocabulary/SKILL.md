---
name: product-vocabulary
description: Speak the project's own language by using its vocabulary terms, ask what an unfamiliar or ambiguous word means, and record corrections and new terms as term documents with evidence.
---

# Product Vocabulary

The project's vocabulary is its `type: term` documents in `vocabulary/`: each term's preferred name, the other names it answers to (`aliases`), names never to use (`avoid`), a short definition and code anchors (`represents`). The per-turn glossary, `vocabulary_coverage` and `knowledge_context` with `terms` show which words a request uses are already settled.

Use each term's preferred name in replies, delegation messages, code identifiers, UI copy, documents and commit messages, even when the person used an alias. Never write an avoided name; if the person used one, answer with the preferred name once without lecturing. When a phrase is ambiguous (two terms answer to it), ask which business meaning they intend before acting. When a phrase is uncovered and it matters to the work, ask what it means in business terms, not which table or file holds it. Do not invent a synonym the person or the code did not use.

When a person corrects a name ("we call it a pitch, not a brief"; "never say ticket"), record it in the same turn with `vocabulary_correct`: the term's ID when it exists, the corrected name as `preferred`, the replaced name as an `avoid` entry with the reason, and the person's own words as the definition when they gave one. System applies it as human-made (`origin: human`) when their latest message states it, without a review step, and shows it in the project's Vocabulary changed feed where anyone can undo it. If System says the message does not state the change, use their words or ask them to confirm; do not write the term as a draft instead. Use the corrected name straight away. When the person says how to write about a concept ("always name the thread a delivery sandbox serves"), pass it as the term's `instruction` in their words; when they say a term is a kind of or part of another, pass `relations` with the other term's ID. Both are context, never rules, and apply only when their latest message states them.

A term changes what things are called, never what must be done. Do not add or change `constrained_by`, `depends_on` or `constrains` links on a term unless a person asked for that rule; rules remain decisions that a person accepts. Never put private conversation text into a term: a term holds names, a short definition and evidence references only.

A term's definition states business identity and population ("a named set of installations that receive the same release track"), with a counterexample when two concepts are easily confused. Anchors must name things that exist in the code (`table:briefs`, `code:src/brief.ts#Brief`, `route:POST /api/briefs`); check them with `vocabulary_term`.
