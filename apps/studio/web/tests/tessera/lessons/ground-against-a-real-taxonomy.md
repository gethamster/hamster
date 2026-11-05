---
type: Lesson
title: "Test cohort prompts against a real customer taxonomy"
supabuild:
  status: proposed
  applies_to: [cohort-builder]
  capture_id: tessera-cohort-grounding-demo-taxonomy
  source: ["thread-operation:seed-thread-grounding-failure/message-operation:seed-priya-grounding-figma"]
  rationale: "Grounding passed every test against a shared list of event names and then failed on 14 of the 41 prompts Dana's team typed in their beta. Her team types event names the way they say them in standup, and the shared list never did that."
---
# Test cohort prompts against a real customer taxonomy

Owner: Priya Sharma.

In the beta, grounding ran against a shared list of about 60 tidy event names, not Dana's taxonomy of over 400, many with legacy names like `kyc_v2_done_new`. Names her team uses every day came back unmatched, and some words they typed were not in their own taxonomy either.

When a change touches cohort grounding or the grounding-failure state, run the prompt set against at least one beta customer's real taxonomy, copied into a per-customer taxonomy table with their permission. A pass on the shared list alone does not count as tested. Say in the thread result which taxonomy was used and how many prompts failed to ground.
