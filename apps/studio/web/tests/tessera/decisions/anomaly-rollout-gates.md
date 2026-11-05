---
type: Decision
title: "Anomaly model moves 5%, 25%, 100% on false-positive rate"
supabuild:
  status: proposed
  applies_to: [anomaly-detection]
  rationale: "Customers stop reading insight cards after a few wrong alerts. The false-positive rate on baseline traffic is the number that decides each rollout step."
---
# Anomaly model moves 5%, 25%, 100% on false-positive rate

Owner: Marcus Rodriguez. Co-owner: Sarah Chen.

- The anomaly detection model rolls out to 5%, then 25%, then 100% of customers, behind a per-customer feature flag.
- Each step holds for 7 days. It advances only if the false-positive rate on labelled baseline traffic stayed under the bar for the whole window.
- Only customers inside the current step get anomaly insights or alerts. Everyone else sees nothing new.
- Sarah signs off before the 100% step, because that is the step customers see at Resolve 2026.
