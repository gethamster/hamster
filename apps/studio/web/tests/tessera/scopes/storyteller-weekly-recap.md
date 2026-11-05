---
type: Scope
title: "Weekly retention recap from the storyteller"
supabuild:
  status: proposed
  applies_to: [retention-storyteller]
  rationale: "Dana's team asked for saved cohorts in the storyteller, and a Monday recap in the dashboard keeps them coming back to the cohorts they already saved without adding a new query path."
  links:
    - rel: depends_on
      target: ../features/retention-storyteller.md
    - rel: constrained_by
      target: ../decisions/storyteller-reads-saved-cohorts.md
---
# Weekly retention recap from the storyteller

Owner: Sarah Chen.

## Requirements

1. Every Monday at 09:00 in the workspace time zone, the `retention-storyteller` service writes one recap per workspace.
2. The recap covers up to 5 saved cohorts the workspace pinned, with one paragraph per cohort on how week-over-week retention moved and which event the move lines up with.
3. All reads go to the `analytics-read-replica`. If the replica is more than 10 minutes behind, the recap waits and retries hourly until noon, then skips the week.
4. The recap shows in the dashboard as a card with its "data as of" time.
5. Workspaces with no saved cohorts get no recap.

## Acceptance criteria

- The 5 cohort limit, the lag retry and the skip each have a test.
- No recap ever reads an unsaved cohort.
- Behind a feature flag, off for every workspace until after Resolve.

Out of scope: Slack delivery, choosing the day or time, and recaps for single cohorts on demand.
