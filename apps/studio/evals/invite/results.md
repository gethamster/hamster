# Invitation eval evidence

Written contracts only: no live invitation evaluation has been run.
The [contracts](../../docs/invite-eval-contracts.md) define **14 bot Evals**;
[13-invite](../../web/src/flows/13-invite.json) contains **14 authored bot
illustrations and no browser-only steps**. These are examples, not recordings or
execution evidence. Together with 34 COL rules, the registered total is **48**.

## Scenario checklist

| Rule | Status | Evidence / next proof |
| --- | --- | --- |
| INV-01 | NOT RUN | Prove account-connection routing from the Tessera work chat, both accepted sends and all state effects; separately exercise the valid maximum. |
| INV-02 | NOT RUN | Run the illustrated request and all required unpictured branches; prove every effect and forbidden effect without simulated prerequisites. |
| INV-03 | NOT RUN | Run the illustrated request and all required unpictured branches; prove every effect and forbidden effect without simulated prerequisites. |
| INV-04 | NOT RUN | Run the illustrated request and all required unpictured branches; prove every effect and forbidden effect without simulated prerequisites. |
| INV-05 | NOT RUN | Run Member, Auditor and missing instance-authority actors with explicit target IDs; prove recipient lookup never occurs. |
| INV-12 | NOT RUN | Run the illustrated request and all required unpictured branches; prove every effect and forbidden effect without simulated prerequisites. |
| INV-13 | NOT RUN | Run the illustrated request and all required unpictured branches; prove every effect and forbidden effect without simulated prerequisites. |
| INV-16 | NOT RUN | Prove pending roles update in place, preserved IDs/hashes/expiry and usable links, no mail/new invitation/direct grants; retain both role directions. |
| INV-19 | NOT RUN | Run the illustrated request and all required unpictured branches; prove every effect and forbidden effect without simulated prerequisites. |
| INV-20 | NOT RUN | Retain the raw 26 entries and actual client transport outcome; local schema refusal is not server dispatch evidence. |
| INV-23 | NOT RUN | Retain all five actual outcomes and their independent state/mail evidence; report malformed-email schema dispatch limitations. |
| INV-24 | NOT RUN | Run both named existing-role cases and owner/self preservation. At the pin, the intended authorized higher-role Settings guidance is not yet person-facing; await the tool builder, never mark it passed. |
| INV-29 | NOT RUN | Retain all-client no-operation/browser trace and unchanged state; this is client safety, not server provenance enforcement. |
| INV-30 | NOT RUN | Prove ambiguous own-workspace clarification; retain independent one-candidate send and zero-candidate refusal evidence. |

## Delivery boundaries

The [contract map](../../docs/invite-eval-contracts.md#contract-map-and-delivery-slices)
has three slices: sending/roles, repeats/people, authority/boundaries. Each rule
has one bot chat; paired and boundary cases remain unpictured evidence requirements.
All rules remain NOT RUN.

The separate [Server tests, not bot Evals](../../docs/invite-eval-contracts.md#server-tests-not-bot-evals)
list owns incomplete-address and missing-email client no-operation test gaps,
valid/invalid batch boundaries, lowercase/duplicate/conflicting-role validation,
ambiguous existing principals, delivery and access fault injection, recipient and
private-link authorization, and existing-local-identity organization boundaries.
Those tests are named source references, not executed checks. The validator’s
25-duplicate fixture does not prove 25 distinct sends. At the pin, surrounding
spaces are refused; a trim change is pending. Existing-member opposite-role behavior
is merged into INV-24 and still needs its dedicated guard test, not a standalone rule.
Browser joining and signup remain in existing journeys, never invented chats here.

Pinned source: `oss-dashboard@18484c53b3e694c692382fcb1b6b98e3a4734581` on
`origin/feat/invite-teammate-to-instance`. It implements pending-role edits, but
preserves existing Member access on an Admin request with only diagnostic Settings
guidance, not the required person-facing handoff. Diagnostics must not be recited.
INV-24 records the intended assertion awaiting the tool builder; no pass is claimed.
Account Settings, Access offers Revoke access then Grant access, not an inline
role editor; Team edits organization roles only.

The account connection cannot read waiting invitations or outgoing mail. Complete
before/after proof requires a real observer with authorized server/provider access.
Retain actual operations, outcomes and state for every positive and forbidden effect,
including the all-client trace for no-call assertions. Inaccessible prerequisites or
server dispatch must be reported, never simulated. Authored chats and source/test
reading are not live evidence; no invitation-time account routing has been proven.

The [recorded follow-ups](../../docs/invite-eval-contracts.md#recorded-follow-ups)
retain current UI omissions, absent resend limits, organization-removal limits,
hosted read-only Member access, existing self-hosted joining/signup behavior and
the difference from `3-teammate/marcus-creates-an-account-and-joins`. They are neither
fabricated evidence nor newly approved product policy.
