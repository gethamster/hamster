# ADR 0012: Product vocabulary learned from conversations and code

Status: accepted for implementation, 4 November 2026. Builds on ADR 0010 (reliable
context and the first learning loop) and ADR 0011 (private memory files, forgetting
and dreaming). Source base: `oss-system` main `6f21af5a`. The investigation and plan
are in `docs/investigations/product-ontology/`.

## Context

Agents named a customer's concepts in their own words. A team that says "pitch" got
"brief"; a request for "tenant groups" did not find the rules the team wrote about
"release cohorts", because guidance selection matched `applies_to` keys lexically and
had no synonyms. Knowledge had no place for the team's own names, and the maintenance
skill discouraged writing a glossary. Studio also shipped built-in brief, criteria and
plan artifact types that nothing created on purpose any more but that still gated
release acceptance.

## Decision

**Terms are knowledge.** A `type: term` OKF document in `vocabulary/` names one concept
in the project's words: `supabuild.term` holds `preferred`, verbatim `aliases`, `avoid`
names with reasons, a `definition` (business identity and population), optional
`identity` and `states`, `represents` (code anchors such as `table:briefs`,
`code:src/brief.ts#Brief`, `route:POST /api/briefs`) and `origin` (`seed`, `learned` or
`human`). Publication refuses malformed or unsourced terms, two terms for one capture,
and two current terms silently sharing a name (they must link `ambiguous_with` or one
must supersede the other). A term keeps its stable ID across changes.

**Selection speaks the vocabulary; binding is unchanged.** An accepted term the request
names (by any name, including an avoided one) seeds the guidance closure, so rules a
person linked to it with `constrained_by` or `depends_on` apply whichever name was used,
and its names and keys extend `applies_to` matching with `matched: "alias"`. Terms are
never required guidance: applicable accepted terms form a capped `vocabulary` bucket,
pinned by content hash in delivery bindings. Proposed terms change nothing. A project
without terms selects and renders exactly as before.

**Agents use it.** Chief's per-turn recall carries a fenced glossary of the terms the
message names; `knowledge.context` reports `coverage` (matched, avoided, ambiguous,
proposed, uncovered) for the phrases a request uses; delegation messages carry a
vocabulary block; the System MCP has a read-only `vocabulary` section. Chief records a
person's correction in the same turn with `vocabulary.correct`; it is applied as
human-made only when the person's newest typed, non-forwarded message states every name
it introduces and supports any new definition (the ADR 0011 attestation), otherwise the
message is learned from by the next run.

**Inventories anchor terms.** Studio computes an inventory of each project repository at
a commit (`system-product-inventory`: lexical scanners for packages, public types,
exports, routes, SQL tables and columns, environment reads, CLI commands, document
headings) from source it fetched itself: the project's GitHub repositories at their
branch head, or an operator-approved local checkout (`STUDIO_VOCABULARY_SOURCES_JSON`).
It is stored as a digest-verified object with a receipt, rescanned when code moves, and
never accepted from an agent, because it is the verifier's veto.

**Learning is project-mode dreaming, applied automatically.** The ADR 0011 loop also
claims projects: due when new evidence waits past a 6-hour cadence, when code moved, on
first connection (bootstrap, one area at a time), or for a daily review. Evidence is
people's own human messages in project threads (shared) and in their own Chief sessions
(private), inventory changes, and names delivery had to invent. A run leases shared
evidence and at most one author's private evidence, runs in that author's isolated,
confined `vocabulary-dream:<project>` conversation (only `vocabulary.dream_snapshot`
and `vocabulary.dream_propose`), and proposes once. Rust verifies the whole batch:
evidence cited and leased; new names verbatim in cited evidence or the code's
identifiers; definitions supported; anchors offered and resolving; no duplicate of an
existing term; no undeclared collision; no suppressed wording; no links (terms never
carry rules); no instruction-shaped text; current content hashes; human-made terms may
only gain names and anchors; review operations proven (dangling twice, unused 90 days,
or resting only on withdrawn evidence); a seed term folds into another term in any run
when cited evidence names both. Verified changes publish through
`acceptance::system_accept_tx` as accepted by the `System vocabulary` principal with a
receipt per file, record a feed entry, and settle evidence in one transaction. Nobody
approves before; people Undo, mark Not a term, or Correct in the Vocabulary changed feed,
and each writes a suppression so the wording is not learned again from the same
evidence.

**Private text stays private.** A term published from private evidence holds names and a
short definition only, citing evidence by opaque reference. A brand-new name only
private messages use is held until shared material (code, docs, a project thread) uses
it too. This narrows ADR 0011's "private evidence never leaves except by the owner
sharing" to: private *text* never leaves; names learned from it may become team
vocabulary under these rules. Forgetting withdraws the evidence; a term resting only on
withdrawn evidence is retired by review.

**Rules still need a person.** Learned and corrected terms change what things are
called, never what must be done: decisions, methods and lessons keep human acceptance.

**Seed vocabulary replaces built-in types.** Brief, criteria and plan are no longer
artifact types (stored rows read as documents). Every project starts with seed terms
Brief, Spec, Plan, Task and Release (`origin: seed`), which learning and people
override; an Undo restores the seed.

**Delivery is checked, not blocked.** `terminology.check` reports avoided names in the
code and text a delivery added, recorded as a validation run in the thread environment
(so a recovered environment reruns it) and carried into the Result with any `newTerms`
the delivery introduced, which become evidence. It never blocks completion (D5).

## Consequences and limits

- One migration (`0083_product_vocabulary`): settings and schedule, inventory receipts,
  evidence, suppressions, the change feed, project runs, and the retired-type rewrite.
  Vocabulary runs have their own table and a cap of one; private dreaming keeps its two.
- Knowledge revisions may hold 2,048 files and 16 MiB, and publications may send deltas.
- Verification is lexical, like ADR 0011's. Thresholds are tuned from undo rates.
- `part_of` constraint inheritance, an organization vocabulary across projects, blocking
  terminology checks and per-organization quiet hours are deferred.
