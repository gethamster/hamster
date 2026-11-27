# Learning eval results

The [contracts](../../docs/learning-eval-contracts.md) describe observable
workflows. Existing source and tests informed their expected outcomes. The first
live run in this family is LEARN-06's, below.

## Scenario checklist

| Scenario | Status | Evidence |
| --- | --- | --- |
| LEARN-01 | NOT RUN | Retain the delegated client attestation, fact ID and version, exact replay and repeated-wording result, fresh client search and actual answer, and a second member and shared Delivery control. |
| LEARN-02 | NOT RUN | Retain the shared correction reference, capture ID, publication and duplicate refusal, Ben’s decision request and proposal read, proposed and accepted revisions, Ben’s receipt, and bindings before and after acceptance for a matching and unrelated scope. |
| LEARN-03 | NOT RUN | Keep the original and corrected versions, stale-version refusal, forget receipt, new-turn recall/search, suppression and reindex result, and explicit remember-again receipt. Keep prior chat history separate from current memory. |
| LEARN-04 | NOT RUN | Retain the human-source capture, verified run identity and outcome, fact origin and citation, and a fresh read and answer after settlement. Include forwarded and shared-message controls and prove no project publication. |
| LEARN-05 | NOT RUN | Retain the isolated snapshot and verifier result for a protected edit and quoted instruction, unchanged memory head on rejection, and the owner-only offer from a separate supported run. Confirm project knowledge is unchanged. Use the owner-authenticated browser API for status evidence because this build has no lesson-offer screen. |
| LEARN-06 | PARTIAL | On 2026-11-27, see [LEARN-06 first live run](#learn-06-first-live-run). Code and private evidence, applied batches, System receipts, learned term revisions and the private-only hold were retained; shared thread-message evidence and the next Chief context read were not exercised. |
| LEARN-07 | NOT RUN | Keep the prior and corrected or undone feed entries, term revisions and attribution. Run learning again with conflicting evidence and prove it cannot rewrite the human correction or reintroduce the suppressed term. |
| LEARN-08 | NOT RUN | Retain imported and stored bytes, document ID and before/after revisions, the stale-save refusal, historical read, and a search hit beyond the first unfiltered page. Include an unreadable-record control. |
| LEARN-09 | NOT RUN | Keep the old accepted, proposed replacement, accepted replacement and historical revisions, reviewed acceptance or retirement receipts, and matching bindings at each transition. Include a rejected replacement and unrelated scope control. |

## LEARN-06 first live run

Run on 2026-11-27 on a local `cargo dev` stack (slot 3) at oss-system `bb32c223`
(vocabulary phase 1: Our Git scan, no wait for a quiet project, status over MCP).
The project held a one-commit snapshot of oss-system main (`b97169f0`, 3,183 files)
in the stack's Our Git, two published documents, and one delivery thread left
`waiting` for a coding subscription for the whole run. Calls went through the
live-eval MCP harness as the seeded founder.

- **Capture.** Three Discovery asks sent over MCP were captured as private
  (`personal`) evidence: `eaeaf7b5`, `29059737`, `75471542`.
- **Code.** Studio's five-minute check scanned the Our Git base branch on its own:
  14,883 anchors in 17 bootstrap areas (identifiers capped, `incomplete:
  identifiers`).
- **Runs.** 20 runs: 12 applied, 7 no change, 1 rejected (8
  `unsupported_definition` refusals, which reject the whole batch). The
  vocabulary grew from the 5 starter terms to 21 (18 learned, 3 seed). First
  applied change: run `f2a11c03`, change `b7181474`, term `1cf87ae1` (Agent),
  revision `fe0411aa`, accepted by System vocabulary.
- **While delivery runs.** With the schedule set due by hand and the delivery
  still `waiting`, a `learn` run (`0afe2950`) was claimed 8 seconds later.
- **Private-only hold.** "Sandbox recycle", named only in `75471542`, was held,
  not published: `read vocabulary/status` lists it under `held`, and
  `read vocabulary` does not.
- **Not exercised.** Shared thread-message evidence and the next Chief context
  read and scoped output.

Findings: many bootstrap terms name code folders ("A discovery area in
oss-system covering …") because area evidence is only identifiers and anchors;
one unbacked definition rejects a whole batch, and the next run then often
proposes no change for its area.
