---
type: Scope
title: "Show unmatched words when a cohort prompt fails to ground"
supabuild:
  status: proposed
  applies_to: [cohort-builder]
  rationale: "In Dana's beta, 14 of 41 prompts failed to ground and the builder showed an empty cohort, so her team assumed their data was missing. Showing the words we could not match, then the closest terms, tells them what to change."
  links:
    - rel: depends_on
      target: ../features/nl-cohort-builder.md
---
# Show unmatched words when a cohort prompt fails to ground

Owner: Priya Sharma.

## Requirements

1. When any part of a prompt does not match the customer's event taxonomy, the builder shows an error state and no cohort result.
2. The error state lists the unmatched words first, in the order they appear in the prompt, and highlights them in the prompt field.
3. Under each unmatched word it offers up to 3 closest taxonomy terms, ranked by text match and then by event volume over the last 30 days.
4. Picking a term replaces the word in the prompt and runs grounding again.
5. If no term is close enough, the state says so and links to the customer's taxonomy page.
6. The error is announced to screen readers as a status message (WCAG 2.1, 4.1.3).

## Acceptance criteria

- Each of the 14 failed prompts from Dana's beta shows the error state when run against a copy of her team's taxonomy.
- An empty cohort is never shown for a prompt that failed to ground.
- The feature flag is off by default until the Nov 5 run-through.

Out of scope: adding events to a customer's taxonomy from the builder, synonym editing, and changes to the cohort filter review screen.
