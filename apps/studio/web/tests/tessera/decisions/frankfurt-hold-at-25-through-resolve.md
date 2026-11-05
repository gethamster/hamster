---
type: Decision
title: "Hold EU-Frankfurt at the 25% step through Resolve week"
supabuild:
  status: proposed
  applies_to: [frankfurt-cutover, ingest-gateway]
  rationale: "The 25% step has been clean since Sep 22, and the 100% step would land on the week we expect the most traffic of the year with Marcus out two days. Moving after Resolve, when the whole team is around to watch it, seems safer to me."
  links:
    - rel: constrained_by
      target: cutover-rollback-bar.md
    - rel: references
      target: ingest-schema-freeze.md
---
# Hold EU-Frankfurt at the 25% step through Resolve week

Owner: Jordan Kim, SDK + Reliability.

Proposal:

- EU-Frankfurt stays at 25% until Friday Nov 13. The earliest 100% step is Tuesday Nov 17.
- I run the cutover checklist Wednesday Nov 4 as a dry run, and again the day before the 100% step, so the rollback command and abort thresholds for 100% are written and tested ahead of time.
- Marcus runs the 100% step and I sign off on the go.
- If the 25% step trips any abort threshold during Resolve week, we roll back to 5% as the bar says.

What it costs:

1. [The DDL freeze](ingest-schema-freeze.md) stays on at least two more weeks. The billing meter and OTLP ingest already work around it.
2. EU customers keep the split routing a bit longer.

I don't want a 100% rollback on keynote day, when consumer lag on the shared path would hit every EU dashboard.
