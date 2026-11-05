---
type: Decision
title: "Cohort builder and dashboard reads run on the analytics read replica"
supabuild:
  status: proposed
  applies_to: [cohort-builder, dashboard-reads]
  rationale: "Ingest shards are busy with writes and the rebalance. Cohort queries on those shards were the main source of the query timeouts customers saw this quarter."
  links:
    - rel: constrained_by
      target: ingest-schema-freeze.md
---
# Cohort builder and dashboard reads run on the analytics read replica

Owner: Marcus Rodriguez, Platform + Ingest.

- Natural-language cohort builder queries, insight card refreshes and dashboard reads go to the analytics read replica.
- Ingest shards serve writes and the rebalance only. Nothing customer-facing reads from them.
- Replica lag is expected. The dashboard shows "data as of" on cohort and insight cards instead of hiding it.
- If the replica falls more than 10 minutes behind, cohort queries fail with a clear error. They do not fall back to the ingest shards.
