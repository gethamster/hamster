---
type: Method
title: "How Tessera delivers a thread"
supabuild:
  status: proposed
  rationale: "The starting Supabuild method, plus the checks this team keeps getting burned on."
---
# How Tessera delivers a thread

1. Align. Restate the accepted scope and its acceptance criteria. Ask the thread owner if anything is unclear before writing code.
2. Inspect. Read the decisions bound to the scope and the threads already in flight on the same area.
3. Implement in `tesseralabs/tessera-app` on a branch for the thread. Customer-visible changes go behind a feature flag.
4. Validate. Tests sit next to the code they cover and fail without the change. Anything that touches the ingest pipeline names its rollback.
5. Reconcile. If what you find disagrees with the scope or a decision, stop and ask on the thread. Do not work around an accepted decision.
6. Deliver. Say what changed, what was tested and what was not.
