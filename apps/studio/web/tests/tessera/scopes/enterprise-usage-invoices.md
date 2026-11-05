---
type: Scope
title: "Enterprise invoices from the billing meter"
supabuild:
  status: proposed
  applies_to: [billing-meter]
  rationale: "The Enterprise tier is blocked on invoices that match what customers see in their dashboards. With the meter in its own table we can bill from it now."
  links:
    - rel: constrained_by
      target: ../decisions/billing-meter-own-table.md
---
# Enterprise invoices from the billing meter

Owner: Marcus Rodriguez. Customer communication: Sarah Chen.

## Requirements

1. Enterprise invoices bill events above the contract allowance, using counts from `billing-meter`.
2. Anomaly explainer spend above the contract ceiling appears as its own line.
3. Usage is pushed to Stripe Billing metered usage once a day, per customer and edge region.
4. The invoice links to a usage page in the dashboard with the same daily numbers.
5. A customer admin can download the daily counts as CSV.

## Acceptance criteria

- Invoice totals match the meter to the event for a test month.
- A rerun of the daily push does not double bill.
- Tests cover a customer with no overage and one with explainer overage.

Out of scope: Pro tier invoices, changing contract terms, and credits for past months.
