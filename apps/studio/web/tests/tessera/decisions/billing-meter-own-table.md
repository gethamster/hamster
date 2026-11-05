---
type: Decision
title: "Billing meter counts events in its own table"
supabuild:
  status: proposed
  applies_to: [billing-meter, clickhouse-events-ddl]
  rationale: "Stripe Billing Enterprise needs per-customer event counts and the freeze rules out a new column on `events`. A separate table gets us invoices without waiting on Frankfurt."
  links:
    - rel: constrained_by
      target: ingest-schema-freeze.md
---
# Billing meter counts events in its own table

Owner: Marcus Rodriguez, Platform + Ingest.

The Enterprise tier missed its Sep 30 target because the first plan added a `billable` column to `events`, which [the DDL freeze](ingest-schema-freeze.md) does not allow.

- `billing-meter` reads the ingest Kafka topic as its own consumer group and writes hourly counts to a new ClickHouse table, `billing_meter_hourly`: customer, edge region, hour, event count, OTLP count.
- No change to `events`, its views or its projections.
- Counts are idempotent per Kafka offset range, so a consumer restart does not double count.
- Stripe Billing metered usage is pushed once a day from this table.
- Each night the meter is checked against `events` for 20 random customers. A gap over 0.5% pages Marcus.
