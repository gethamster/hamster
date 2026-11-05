---
type: Reference
title: "EU-Frankfurt cutover log"
supabuild:
  applies_to: [frankfurt-cutover, ingest-gateway]
  links:
    - rel: references
      target: ../decisions/cutover-rollback-bar.md
---
# EU-Frankfurt cutover log

Owner: Marcus Rodriguez. Steps follow [the rollback bar](../decisions/cutover-rollback-bar.md). Traffic routes through `ingest-gateway-fra-1` and `ingest-gateway-fra-2` in `production-eu`.

- Jun 14, 5% step. Kafka consumer lag passed 4 minutes after 25 minutes. The rollback command was not written down and rollback took 40 minutes. Step abandoned.
- Jul. Shard rebalance in the fanout tripped query timeouts. Pending ALTERs re-ran on each rebalance. DDL freeze in place, cohort reads moved to the replica. No routing steps this month.
- Aug 18, 5% step re-run with the checklist. Rollback dry-run on staging beforehand. Clean for 7 days: p95 query latency under 1.2 s, consumer lag under 40 s.
- Sep 22, 25% step. Abort thresholds: p95 query latency 1.5 s, consumer lag 120 s, ingestion lag per region 60 s. Clean through the first 24 hours.
- Oct. 25% holding. One consumer lag peak of 95 s on Oct 14 during a Kafka broker restart, under the threshold. Freeze still on.
- Nov 3. Still at 25%, freeze still on. Jordan runs the checklist Wednesday Nov 4 as a dry run for the 100% step while Marcus is out Thursday and Friday. Jordan is writing up a proposal to hold at 25% through Resolve week.
