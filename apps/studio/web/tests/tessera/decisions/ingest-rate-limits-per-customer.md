---
type: Decision
title: "Ingest rate limits are set per customer, with burst by tier"
supabuild:
  status: proposed
  applies_to: [ingest-gateway, api-v2]
  rationale: "In October the flat 5,000 events/s limit answered Ravi's LLM gateway with 429s during short bursts the pipeline could have absorbed, and once its retries ran out those events were dropped. Limits per tier with a short burst keep consumer lag safe and still let spiky traffic through."
  links:
    - rel: references
      target: ../features/api-v2-otlp-ingest.md
---
# Ingest rate limits are set per customer, with burst by tier

Owner: Marcus Rodriguez, Platform + Ingest.

- `ingest-gateway` enforces one sustained limit per customer, across SDK, API v1 and OTLP traffic: Free 500 events/s, Pro 5,000 events/s, Enterprise set in the contract.
- Every tier can burst to 3x its limit for up to 60 s. After that the sustained limit applies again.
- The limit is counted per edge region over a 10 second window.
- Over the limit, the gateway answers 429 with a `Retry-After` header. The SDKs already back off on 429.
- Dropped events show on the customer's ingest health page.
- Raising a customer's limit needs Marcus or Jordan on the thread.

Changed in October: the first version was a flat 5,000 events/s. Ravi's gateway retries in bursts of 12,000 to 14,000 events/s for under a minute, and the flat limit answered them with 429s until the retries ran out and the events were dropped.
