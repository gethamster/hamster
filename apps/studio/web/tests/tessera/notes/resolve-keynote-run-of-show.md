---
type: Reference
title: "Resolve 2026 keynote run of show"
supabuild:
  applies_to: [cohort-builder, anomaly-detection, retention-storyteller]
  links:
    - rel: references
      target: resolve-2026.md
---
# Resolve 2026 keynote run of show

Owner: Sarah Chen. For the Sunday, November 8 keynote at [Resolve 2026](resolve-2026.md). Run-through on Thursday, November 5.

The keynote is recorded, but Sarah drives the demo live in a real customer-facing Tessera workspace from the stage laptop. In order:

1. Cohort builder (about 4 minutes). Type a prompt, review the filters, save the cohort. Then type one prompt with a word that is not in the taxonomy to show the grounding error state.
2. Anomaly insights (about 3 minutes), only if Sarah signs off the 100% step on November 5 after the 25% hold ends. Show one insight card and the dashboard view it links to.
3. Retention storyteller (about 3 minutes) on the cohort saved in step 1.

If a step is not live for every customer by Sunday morning, or misses during the run-through, it is cut from the stage, and we don't swap in a demo-only build or a recording.

Backstage:
- Marcus: `analytics-read-replica` lag and `cohort-builder` error rate. He calls a cut if lag passes 5 minutes. Marcus is out for the Thursday run-through, so Jordan watches both that day.
- Jordan: `ingest-gateway-fra-1` and `ingest-gateway-fra-2` on `production-eu`, plus Kafka consumer lag for EU-Frankfurt.
- Priya: a mirror of the stage laptop, to flag anything that renders wrong.
