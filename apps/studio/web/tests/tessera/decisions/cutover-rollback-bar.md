---
type: Decision
title: "Every cutover step names its rollback before it runs"
supabuild:
  status: proposed
  applies_to: [frankfurt-cutover, regional-cutover]
  rationale: "Shard rebalance keeps tripping ClickHouse query timeouts under sustained load. If a regional routing step goes wrong we need a tested way back, not a plan written during the incident."
---
# Every cutover step names its rollback before it runs

Owner: Jordan Kim, SDK + Reliability. Co-owner: Marcus Rodriguez.

Regional ingest routing moves in three steps: 5%, 25%, then 100% of customer traffic for the region. Before each step the thread records:

1. The rollback command and who runs it.
2. Who is on call for the next 24 hours.
3. The abort thresholds: p95 dashboard query latency, Kafka consumer lag on the ingest pipeline, and ingestion lag per edge region.

A step goes ahead only after Jordan signs off on the thread. If any threshold trips, roll back first and debug second.
