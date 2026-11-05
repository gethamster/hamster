---
type: Decision
title: "Freeze ClickHouse events table DDL until the EU-Frankfurt cutover is signed off"
supabuild:
  status: proposed
  applies_to: [clickhouse-events-ddl, frankfurt-cutover]
  rationale: "Pending ALTERs re-ran during every shard rebalance in the multi-region fanout and tripped query timeouts under sustained load. Customers with global apps already see one-sided gaps in their dashboards. One moving part at a time until Frankfurt is cut over."
  links:
    - rel: references
      target: cutover-rollback-bar.md
---
# Freeze ClickHouse events table DDL until the EU-Frankfurt cutover is signed off

Owner: Marcus Rodriguez, Platform + Ingest.

No DDL on the ClickHouse `events` table, its materialized views or its projections, in any edge region (US-East, US-West, EU-Frankfurt), until the EU-Frankfurt POP cutover is signed off. That includes new columns, type changes, skip indexes and TTL changes.

- Kafka topic payloads on the ingest pipeline are frozen the same way. The API v2 OTLP endpoint maps into the existing fields.
- New tables are fine. Derived per-customer data goes in its own table and is read from the analytics read replica.
- An exception needs Marcus and Jordan on the thread, with the rollback step written down before anything runs.

The freeze lifts when the cutover passes the rollback bar in cutover-rollback-bar.md.
