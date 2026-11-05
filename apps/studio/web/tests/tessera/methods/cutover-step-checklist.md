---
type: Method
title: "Cutover step checklist"
supabuild:
  status: proposed
  applies_to: [frankfurt-cutover]
  rationale: "The June 14 step went ahead without a written rollback and it took 40 minutes to get back. This is the list I run before every step now."
  links:
    - rel: depends_on
      target: ../decisions/cutover-rollback-bar.md
---
# Cutover step checklist

Owner: Jordan Kim, SDK + Reliability.

Run this the day before each routing step, and post the result on the step's thread.

1. Write the rollback command in the thread, with who runs it. Dry-run it on staging and paste the output.
2. Name the on-call engineer for the next 24 hours, and a backup.
3. Copy the abort thresholds from [the rollback bar](../decisions/cutover-rollback-bar.md) with today's numbers: p95 dashboard query latency, Kafka consumer lag, ingestion lag per edge region.
4. Check that no DDL or Kafka payload change is queued against the freeze.
5. Open the consumer lag and query latency dashboards and confirm they show the region.
6. Post go or no-go. A step runs only after Jordan's go.
7. During the step, watch for 30 minutes. If any threshold trips, roll back first.
8. Add an entry to the cutover log within the day.
