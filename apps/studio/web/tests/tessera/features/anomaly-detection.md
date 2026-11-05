---
type: Feature
title: "Anomaly detection"
supabuild:
  applies_to: [anomaly-detection]
  links:
    - rel: constrained_by
      target: ../decisions/anomaly-rollout-gates.md
    - rel: constrained_by
      target: ../decisions/cohort-queries-read-replica.md
---
# Anomaly detection

Part of AI Insights GA. Model and infra owner: Marcus Rodriguez. Product owner: Sarah Chen.

The model watches each customer's key metrics per cohort and writes an insight card when a metric moves outside its expected range. Each card names the cohort, the metric, the size of the move and the time window, and links to the dashboard view behind it.
