---
type: Feature
title: "API v2 OTLP ingest endpoint"
supabuild:
  applies_to: [api-v2, ingest-gateway]
  links:
    - rel: constrained_by
      target: ../decisions/otlp-maps-to-existing-fields.md
    - rel: constrained_by
      target: ../decisions/ingest-rate-limits-per-customer.md
---
# API v2 OTLP ingest endpoint

Part of API v2. Owner: Jordan Kim. Ingest side: Marcus Rodriguez.

Customers who already run OpenTelemetry send logs and spans to Tessera without our SDK. The endpoint accepts OTLP over HTTP (protobuf and JSON) at `/v2/otlp/v1/logs` and `/v2/otlp/v1/traces`, authenticated with the customer's ingest key.

- Served by `ingest-gateway` in every edge region, behind the same per-customer rate limits as SDK traffic.
- Fields map into the existing `events` columns while the DDL freeze holds.
- Metrics are not accepted yet.
- Ravi's team and two other AI-native customers asked for it first, so their LLM gateways can send traces directly.
