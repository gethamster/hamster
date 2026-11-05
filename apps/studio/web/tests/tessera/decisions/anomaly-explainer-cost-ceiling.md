---
type: Decision
title: "Flat $400 cap on explainer spend per customer"
supabuild:
  status: proposed
  applies_to: [anomaly-detection]
  rationale: "At the August 5% step, the explainer's LLM calls cost us about $180 per customer per month on average, with a few customers past $600. We need a ceiling before the 25% step multiplies that."
  links:
    - rel: constrained_by
      target: anomaly-rollout-gates.md
---
# Flat $400 cap on explainer spend per customer

Owner: Marcus Rodriguez, Platform + Ingest.

- `anomaly-explainer` tracks model spend per customer per calendar month.
- At $400 for a customer, the explainer stops writing explanations for that customer until the next month.
- Anomaly detection keeps running. Insight cards still show the cohort, metric, size of the move and time window, without the explanation paragraph.
- At $300 the customer's admin gets one notice in the dashboard.
- The ceiling is the same for every tier for now. We revisit it at the 25% step with real spend numbers.
- Only customers inside the current anomaly rollout step count, since nobody else gets explanations.
