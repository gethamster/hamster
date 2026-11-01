# Native delivery evidence

Use `system_team_status` for the current delivery state, bound baseline, coding
attempts, and pending questions. Preserve the exact artifact and review references
returned by owning operations. When checking whether
an execution checkpoint matches a reviewed checkpoint, use
`system_checkpoint_evidence` for the exact document and both checkpoint IDs and
compare `contentDigest`. Equal digests establish content equivalence; they do not
approve an unreviewed version. Keep the owning review's version and checkpoint
reference.

Read the full `document_revision` only when its contents are needed to answer or
edit, and reuse evidence already read during the current decision. Reinspect after
a state change or conflict instead of repeatedly fetching unchanged work and
document bodies. Workspace command results contain compact owning metadata;
preserve submitted operation IDs even when the owning result has no operation
receipt.
