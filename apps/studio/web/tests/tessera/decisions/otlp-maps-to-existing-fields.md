---
type: Decision
title: "OTLP maps into existing event fields"
supabuild:
  status: proposed
  applies_to: [api-v2, clickhouse-events-ddl]
  rationale: "Customers asked for OTLP before Resolve and the freeze will still be on. Every OTLP field we need already has a place in `events`, so we can ship the endpoint without a DDL exception."
  links:
    - rel: constrained_by
      target: ingest-schema-freeze.md
---
# OTLP maps into existing event fields

Owner: Jordan Kim, SDK + Reliability.

While [the DDL freeze](ingest-schema-freeze.md) holds, the API v2 OTLP endpoint writes into the fields `events` already has:

- Log record or span name goes to `event_name`.
- Timestamp goes to `timestamp`. Observed time is dropped.
- Resource and record attributes go into the existing `properties` map, keys kept as sent, values as strings.
- `service.name` goes to `app_id`.
- Trace and span ids go into `properties` as `otel.trace_id` and `otel.span_id`.

Anything that does not fit is dropped and counted per customer. Nothing in the Kafka payload changes. When Frankfurt is signed off and the freeze lifts, we look at real columns for trace ids again.
