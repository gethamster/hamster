# Native delivery evidence

Use `team_status` for the current delivery state, bound baseline, coding
attempts, and pending questions. Preserve the exact artifact and review references
returned by owning operations.

When a follow-up needs unpublished code from a prior delivery, preserve its exact
checkpoint instead of recreating the implementation. In the delivery sandbox,
check out the required repositories, then use `restore_code_checkpoint` with the
recorded checkpoint ID before editing. Inspect every repository's restore status;
`kept_existing` does not mean the saved code was restored. Validate the restored
code and publish through the current thread's normal Source flow, retaining the
prior thread and checkpoint references. Restoration alone is not delivery.

Read the full `document_revision` only when its contents are needed to answer or
edit, and reuse evidence already read during the current decision. Reinspect after
a state change or conflict instead of repeatedly fetching unchanged work and
document bodies.
