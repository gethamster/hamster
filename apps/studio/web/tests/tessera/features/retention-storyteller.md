---
type: Feature
title: "Retention storyteller"
supabuild:
  applies_to: [retention-storyteller]
  links:
    - rel: constrained_by
      target: ../decisions/storyteller-reads-saved-cohorts.md
---
# Retention storyteller

Part of AI Insights GA. Product owner: Sarah Chen. Infra: Marcus Rodriguez. UX: Priya Sharma.

The storyteller turns a saved cohort's retention curve into a short narrative a product team can read in a minute. For example: "Week 2 retention for Pro tier Android users dropped from 41% to 33% after May 12. The drop lines up with the v3.2 SDK release and is concentrated in sessions that crashed on cold start."

- Runs as the `retention-storyteller` service and narrates saved cohorts only, read from the `analytics-read-replica`. See [storyteller-reads-saved-cohorts.md](../decisions/storyteller-reads-saved-cohorts.md).
- Each narrative links to the cohort and the dashboard view behind every number it quotes.
- Shows the "data as of" time of its replica read.
- Ships at Resolve 2026 with the cohort builder and anomaly detection.
