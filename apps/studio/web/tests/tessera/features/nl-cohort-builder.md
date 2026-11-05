---
type: Feature
title: "Natural-language cohort builder"
supabuild:
  applies_to: [cohort-builder]
  links:
    - rel: constrained_by
      target: ../decisions/ingest-schema-freeze.md
    - rel: constrained_by
      target: ../decisions/cohort-queries-read-replica.md
---
# Natural-language cohort builder

Part of AI Insights GA. Product owner: Sarah Chen. UX: Priya Sharma.

Customers type a prompt such as "Pro tier Android users who opened session replay twice and then churned". The builder grounds the prompt against that customer's event taxonomy, turns it into cohort filters, shows the filters for review and saves the cohort.

- Filters run on existing event fields and on per-customer tables built for the builder.
- When grounding fails, the builder says which words it could not match and offers the closest taxonomy terms. Priya owns this error state.
- Ships at Resolve 2026 with anomaly detection and the retention storyteller.
