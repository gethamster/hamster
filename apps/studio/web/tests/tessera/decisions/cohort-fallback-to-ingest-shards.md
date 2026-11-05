---
type: Decision
title: "Fall back to ingest shards when replica lags"
supabuild:
  status: proposed
  applies_to: [cohort-builder, dashboard-reads]
  rationale: "If the replica lags during the keynote, the cohort builder shows a lag error on stage in front of every customer. For the four days around the keynote, a slower query from the shards seems better to me than that error."
  links:
    - rel: references
      target: cohort-queries-read-replica.md
---
# Fall back to ingest shards when replica lags

Owner: Sarah Chen.

Proposal for Resolve week only. Today, when `analytics-read-replica` is more than 10 minutes behind, cohort queries fail with an error (see [the replica decision](cohort-queries-read-replica.md)).

- From Nov 6 to Nov 9, if replica lag passes 10 minutes, cohort builder queries read from the ingest shards instead of failing.
- Fallback queries get a 5 second timeout and a lower priority than writes, so ingest is not slowed down.
- Dashboard reads and insight card refreshes stay on the replica. Only the cohort builder falls back.
- The fallback turns off on Nov 10 and the 10 minute error comes back.

Trade-offs I know about:

1. Shard reads were behind the July query timeouts.
2. This touches ingest, so Marcus and Jordan need to sign off.
