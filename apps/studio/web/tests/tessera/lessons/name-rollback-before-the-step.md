---
type: Lesson
title: "Write the rollback command before a cutover step starts"
supabuild:
  status: proposed
  applies_to: [frankfurt-cutover]
  capture_id: tessera-frankfurt-5pct-rollback-unwritten
  source: ["result:notes/frankfurt-cutover-log.md"]
  rationale: "On the June 14 Frankfurt 5% step nobody had written the rollback command down. Consumer lag tripped and it took 40 minutes to work out how to route traffic back."
---
# Write the rollback command before a cutover step starts

Before any routing step, paste the exact rollback command into the step's thread and dry-run it on staging. Name the person who will run it. In June the command lived in one engineer's shell history, and most of the 40 minutes went to finding the right routing flag while lag kept climbing. The August re-run with the command written down rolled back in a test in under 3 minutes.
