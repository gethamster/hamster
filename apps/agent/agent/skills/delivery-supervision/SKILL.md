---
name: delivery-supervision
description: Dispatch, inspect, steer, and cancel authorized Horde work using durable handles and bounded recovery.
---

# Delivery Supervision

Read the executable plan, current run state, and available authorization before dispatch. Bind work to the intended project, source artifact versions, ownership scopes, and verification outcomes. Use the native delivery capability and retain the returned operationId and run/task handles. Admission is not completion.

Supervise at meaningful state changes. Reuse the actual handle to inspect or steer existing work instead of creating duplicate jobs. Preserve completed results and report partial progress when later work fails. On uncertain dispatch, inspect or retry with the same operationId. Bound repair attempts and pause for a genuine external blocker or required input.

Use system_work_inspect once for the current work version, assigned questions, execution artifact references, and existing review receipts. When checking whether an execution checkpoint matches a reviewed checkpoint, use system_checkpoint_evidence for the exact document and both checkpoint IDs and compare contentDigest. Equal digests establish content equivalence; they do not approve an unreviewed version. Keep the owning review's version and checkpoint reference. Read the full document_revision only when its actual contents are needed to answer or edit, and reuse evidence already read during the current decision. Reinspect after a state change or conflict instead of repeatedly fetching unchanged work and document bodies. Workspace command results contain compact owning metadata; preserve submitted operation IDs even when the owning result has no operation receipt.

When cancellation is requested, stop dependent dispatch and cancel the actual admitted target. Report confirmed cancellation and any already committed results separately. Verify resulting behavior with appropriate smoke or end-to-end evidence. A successful coding job or build does not prove promotion or tenant behavior; hand release follow-up to the release workflow.
