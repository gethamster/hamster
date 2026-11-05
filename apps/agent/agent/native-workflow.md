# Native delivery evidence

Use `team_status` for the current delivery state, bound baseline, coding
attempts, and pending questions. Preserve the exact artifact and review references
returned by owning operations.

Read the full `document_revision` only when its contents are needed to answer or
edit, and reuse evidence already read during the current decision. Reinspect after
a state change or conflict instead of repeatedly fetching unchanged work and
document bodies.
