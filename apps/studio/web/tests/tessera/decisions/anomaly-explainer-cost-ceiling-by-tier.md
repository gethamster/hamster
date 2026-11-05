---
type: Decision
title: "Per-tier cap on explainer spend"
supabuild:
  status: proposed
  supersedes: anomaly-explainer-cost-ceiling.md
  applies_to: [anomaly-detection, billing-meter]
  rationale: "In the first five days of the 25% step, four Enterprise customers hit the flat $400 ceiling and lost explanations. Those accounts are already on contracts, so it makes more sense to agree a monthly number with each of them and bill what goes over it."
  links:
    - rel: constrained_by
      target: anomaly-rollout-gates.md
    - rel: references
      target: ../scopes/enterprise-usage-invoices.md
---
# Per-tier cap on explainer spend

Owner: Marcus Rodriguez, Platform + Ingest.

Replaces the flat $400 per customer ceiling.

- Free: $25 per customer per month.
- Pro: $400 per customer per month.
- Enterprise: the monthly amount in the customer's contract, metered by `billing-meter`, as in [the invoices scope](../scopes/enterprise-usage-invoices.md).
- `anomaly-explainer` checks the ceiling before each call. Free and Pro: at the ceiling, cards keep the detection and drop the explanation paragraph. Enterprise: no pause, spend above the contract amount is billed.
- The admin notice still goes out at 75% of the ceiling.
- Customers outside the current rollout step do not count.

Enterprise customers who run the explainer on every saved cohort get a contract number before the 100% step.
