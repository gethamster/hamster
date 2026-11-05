---
type: Decision
title: "Storyteller narrates saved cohorts only"
supabuild:
  status: proposed
  applies_to: [retention-storyteller, cohort-builder, dashboard-reads]
  rationale: "Ad hoc prompts would put a second query path on the replica right before Resolve. Saved cohorts already have filters a customer reviewed, and they run on the same query path the cohort builder already ships."
  links:
    - rel: constrained_by
      target: cohort-queries-read-replica.md
---
# Storyteller narrates saved cohorts only

Owner: Sarah Chen. Co-owner: Marcus Rodriguez.

- The `retention-storyteller` service writes narratives for saved cohorts only. A customer cannot ask it about an unsaved prompt or a raw filter.
- Every query it runs goes to the `analytics-read-replica`, the same as cohort builder and dashboard reads in [cohort-queries-read-replica.md](cohort-queries-read-replica.md).
- Each narrative shows the "data as of" time of the replica read it used.
- If the replica is more than 10 minutes behind, the storyteller skips that run and shows the last narrative with its date. It does not read from the ingest shards.
- Narratives cover at most 12 weeks of retention per cohort, so one run stays under 30 seconds on the replica for a 30M MAU workspace like Dana's.
