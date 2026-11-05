---
type: Reference
title: "Cohort builder beta: notes from Dana's team"
supabuild:
  applies_to: [cohort-builder]
  links:
    - rel: references
      target: ../features/nl-cohort-builder.md
---
# Cohort builder beta: notes from Dana's team

Owner: Sarah Chen. Notes from the October beta of the [cohort builder](../features/nl-cohort-builder.md) with Dana's team (fintech mobile, 30M MAU), two weeks, five people using it.

- 41 prompts typed, 27 grounded and 14 failed. 9 cohorts saved.
- Most failures were event names that are not in their taxonomy. They typed "kyc complete" (their event is `identity_verified`), "card activated" (theirs is `card_activation_succeeded`) and "app crashed" (crashes come from the SDK, not their product events).
- Two failures were plan words. "Paid users" did not match their `plan_tier` property values.
- Every failed prompt showed an empty cohort with 0 users. Dana's first message to us asked whether their Android data had stopped arriving.
- What they expected: the builder to say which word it did not understand and suggest what they probably meant. Priya's error state comes from this.
- The "data as of" label confused one person when the replica was 3 minutes behind. After we explained it they liked having it.
- Dana wants saved cohorts to show up in the retention storyteller. That is already the plan.
