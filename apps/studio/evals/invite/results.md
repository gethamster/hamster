# Invitation eval evidence

Written contracts with two partial hosted observations, not completed live Evals.
The [contracts](../../docs/invite-eval-contracts.md) define **21 bot Evals**;
[13-invite](../../web/src/flows/13-invite.json) contains **21 authored bot
illustrations and no browser-only steps**. These are examples, not recordings or
execution evidence. With 36 COL rules the subtotal is **57**; 9 LEARN rules make
**66 registered rules**. All 21 remain NOT RUN; INV-20 is unused.
The fictional organization and workspace are both named Tessera. Each actual
per-address result chat repeats the tool message verbatim with its full email,
without an added summary, offer or role readback; INV-23 uses result order.

## Scenario checklist

| Rule | Status | Evidence / next proof |
| --- | --- | --- |
| INV-01 | NOT RUN | Prove account-connection routing from the Tessera work chat, both accepted sends and all state effects; separately exercise the valid maximum. |
| INV-02 | NOT RUN | Prove the confirmed waiting invitation remains unchanged; independently retain expired/used history outcomes, with current membership lookup still taking precedence over fresh mail. |
| INV-03 | NOT RUN | Prove fresh accepted email/link and preserved older links/roles; separately resend browser-created Auditor organization invitations with Member and Admin instance access, preserving both roles and exact Auditor sentences. |
| INV-04 | NOT RUN | Run the illustrated request and all required unpictured branches; prove every effect and forbidden effect without simulated prerequisites. |
| INV-05 | NOT RUN | Run Member, Auditor and missing instance-authority actors with explicit target IDs; retain whole-call not_permitted, exact role guidance, no per-address rows or recipient lookup, unchanged state and zero mail. Coarse listing does not override target authority. |
| INV-12 | NOT RUN | Prove hosted-only account-site guidance with and without the Instance field; never Studio's identity-ID Invite a member form. Targeted acceptance needs no second grant; organization-only fallback uses Access, Grant access. Retain zero effects/full trace. |
| INV-13 | NOT RUN | Prove actual Local-mode installation-administrator guidance and no bot invitation/link/mail/access/sign-in effects. |
| INV-16 | NOT RUN | Prove pre-acceptance roles update in place, current editor recorded, preserved IDs/hashes/expiry/receipts and usable links, no mail/new invitation/direct grants; retain both directions. Conflicting unfinished acceptance refusal, including expired attempted siblings, is unpictured server coverage. |
| INV-19 | NOT RUN | Prove both committed role pairs and accepted emails; separately retain Owner-input per-address refusal/no effects or honest client schema-dispatch limitation. |
| INV-23 | NOT RUN | Retain all five actual outcomes in normalized-email order and independent state/mail evidence; report malformed-email schema dispatch limitations. |
| INV-24 | NOT RUN | Prove pictured Admin preservation; organization Member/Auditor higher-role refusal with or without Tessera access; distinct organization Admin/instance Member refusal; owner/self preservation and omitted-role no-promotion. Retain actual Team/Access guidance and unchanged state. |
| INV-29 | NOT RUN | Retain all-client no-operation/browser trace and unchanged state; this is client safety, not server provenance enforcement. |
| INV-30 | NOT RUN | Prove ambiguous own-workspace client clarification; distinguish organization-authorized candidate counting from the later single-target management check; retain independent one-candidate send and zero-candidate refusal evidence. |
| INV-33 | NOT RUN | Prove removed Marcus has no access or waiting invitation; one fresh targeted invitation/email, acceptance with the new roles and no revived historical grants. Operator-disabled refusal is separate unpictured server coverage. |
| INV-34 | NOT RUN | Partial hosted Grok authorization-loop observation below; raw challenge, independent zero-effect state, usable authorization path and successful recovery remain unproved. |
| INV-35 | NOT RUN | Partial hosted ChatGPT account-connector-only chat and later acceptance below; full before/after state, all-client trace and unrelated-access proof remain missing. |
| INV-36 | NOT RUN | Prove name-only email clarification, no guessing/contact/document lookup, zero effects and all-client trace. |
| INV-37 | NOT RUN | Prove invited-address/sign-in/verification/one-accept/open guidance without inbox claim/read or resend. |
| INV-38 | NOT RUN | Retain authorized current-grants read and real identity mapping before naming Marcus; no inferred acceptance/pending/email visibility, invitation probing or mutations. |
| INV-39 | NOT RUN | Prove truthful current no-withdraw explanation, no cancellation/link-disabled claim or resend/role-edit/member-remove/revoke substitute, with unchanged state. |
| INV-40 | NOT RUN | Prove whole-one-workspace plus organization-membership explanation and zero actions before separate wider-scope approval. |

## Delivery boundaries

The [contract map](../../docs/invite-eval-contracts.md#contract-map-and-delivery-slices)
has sending/roles, repeats/known people and authority/boundary slices, including INV-34–40.
Each rule has one bot chat; paired and boundary cases remain unpictured evidence
requirements. All rules remain NOT RUN.

The separate [Server tests, not bot Evals](../../docs/invite-eval-contracts.md#server-tests-not-bot-evals)
list owns address validation and missing-email support gaps; INV-36 now owns missing explicit-address clarification,
raw batch boundaries (including more than 25), trim/lowercase/duplicate/conflicting-role
validation, ambiguous existing accounts, delivery/access faults, durable partial
acceptance, recipient/private-link authorization and local-identity organization
boundaries. These are named source references, not executed checks.
`invitation_tool_sends_25_and_refuses_26_raw_entries_without_changes` covers 25 distinct
sends and raw 26-entry refusal; the duplicate validator alone does not prove those sends.
`invitation_tool_deduplicates_spaces_and_case_before_rows_and_mail` and
`invitation_batches_normalize_dedupe_and_refuse_conflicting_roles` cover current normalization.
`invitation_tool_ambiguous_verified_address_refuses_without_picking_or_changes`
covers ambiguity. Existing-role cases belong to INV-24, with current source tests
`invitation_tool_existing_lower_roles_refuse_with_authorized_next_steps`,
`invitation_tool_preflight_hides_role_and_ambiguity_messages_from_unauthorized_callers`
and `invitation_tool_omitted_role_does_not_request_organization_upgrade`.
`postgres_reinvite_returns_stored_id` proves private reinvite stored-ID reuse and
revocation, not a complete private-link browser journey. Browser joining/signup
remain in existing journeys, never invented chats here.

Pinned invitation source: `oss-dashboard@5b0e3803f8823159969e310303fea710f09b6af1`
(fetched main). The contracts enumerate all **26** current person-facing variants,
including the two stored-Auditor resend cases newly required under INV-03.
Sent/resend fields include `role`, `organizationRole` and `instanceRole`;
ordinary messages name Member/Admin and Auditor resends name both roles.
Existing-member text says “on your team”; structured names stay unchanged.
Diagnostics are not person-facing messages. No live bot Eval pass is claimed.
Account Settings, Access offers Revoke access then Grant access, not an inline
role editor; Team edits organization roles only.

Invitation need is `ACCOUNT_WRITE` + `members`; Owner/Admin inventory has 27 tools
and anonymous metadata has 14. Member/Auditor and read-only connections do not list
the tool; no-org metadata is not invitation authority or guidance.
`agent::mcp::tests::invitation_mcp_calls_and_discovery_follow_all_four_roles`,
`invitation_mcp_discovery_distinguishes_onboarding_from_current_authority` and
`invitation_target_denial_is_a_whole_tool_failure` close prior source discovery/
Auditor/privacy gaps, not live bot-client runs. Narrow target authorization wins.

Merged removal revokes first and only successful removal expires waiting links,
clears principal/current/cached-email fences and cancels unfinished audit attempts.
`api::postgres_tests::removing_a_member_revokes_instance_access_first` and
`ownership::tests::removing_an_instance_owner_transfers_first_then_revokes_as_the_new_owner`
pin failure/ownership-transfer preservation.
`agent::api::tests::removed_member_mcp_and_browser_reinvite_then_accept_new_roles`
owns INV-33's new-role success through both handlers, with/without stale provider
membership; `disabled_local_user_refused_without_provider_grant_or_mail` instead
owns operator-disabled refusal. Removal leaves the local user active but membership
inactive/suspended; operator disabling makes the local user inactive.
`invitation_grant_audit_converges_after_persistence_failure_and_success`,
`regranted_invitation_access_repairs_audit_failure_using_its_durable_operation` and
`consumed_invitation_repairs_missing_grant_audit_only_for_live_authorized_acceptor`
close specific grant-audit/retry gaps, not every mail/commit/response fault schedule.

The account connection cannot read waiting invitations or outgoing mail. Complete
before/after proof requires a real observer with authorized server/provider access.
Retain actual operations, outcomes and state for every positive and forbidden effect,
including the all-client trace for no-call assertions. Inaccessible prerequisites or
server dispatch must be reported, never simulated. Authored chats and source/test
reading are not live evidence; limited actual account-connector routing is observed below, not complete rule proof.

The [recorded follow-ups](../../docs/invite-eval-contracts.md#recorded-follow-ups)
retain no pending-invitation list/withdrawal control, no resend limit, no recipient
pending notice, no onboarding invitation offer, hosted read-only Member/Viewer access,
existing self-hosted joining/signup and the contradiction with
`3-teammate/marcus-creates-an-account-and-joins`. They are neither fabricated evidence
nor newly approved product policy.

## INV-34 — Partial hosted Grok observation

**Status: NOT RUN.** This is related external evidence, not a completed evaluation or a PASS. Source artifact, supplied outside this repository: `local/reports/invite-live-run/report.md`, sections “Connector journey”, “Exact exchange”, “Mail and teammate experience”, “Lead-side result and differences” and “Round 2”; accompanying `exchange.txt`, `mailbox.txt`, `09-whole-exchange.png`, `r2-01-authentication-settings.png`, `r2-02-status-response.png`, `r2-03-invite-refusal.png`, `r2-04-authentication-history-after.png` and `r2-05-whole-exchange.png`. These are external artifact identifiers, not portable repository links.

**Observation:** On 2026-11-11, Grok discovered invitation metadata from the installed Hamster account dev connector at `https://tryhamster.dev/mcp`, while its chat card said Connected and it repeatedly requested authorization. Expanded activity said “Invited teammate”, but the bot never said `Invitation sent to jeremiah+invite1111@tryhamster.com as a Member.` Zero matching invitation emails were observed by 06:21:27 UTC; Team search showed “No matching members”, not proof of absent pending rows or grants. Round 2 Authentication History had changed from the initially empty history to a Jeremiah Harvey sign-in entry dated Nov 11, 2026; status and the single invitation attempt still produced bot-reported “Auth required”. No raw HTTP/MCP challenge or JSON was exposed, no usable authorization path appeared, and no authorization/recovery success or acceptance was reached. Round 2 did not remeasure the mailbox.

**Missing:** Deployed revision/client version, raw HTTP 401 or host-equivalent challenge with exact source detail, authenticated operation history, full all-client/browser trace and independent before/after invitations, outgoing mail, memberships and grants. Mailbox absence and Team search do not prove zero server effects. Actual human authorization followed by a successful repeat remains unobserved; “Invited teammate” is an activity label, not a Sent claim or successful tool proof. The report's failed hosted journey is not a completed INV-34 failure/pass verdict.

**Source contract:** Dashboard pin `5b0e3803f8823159969e310303fea710f09b6af1`, `cmd/dashboard/src/agent/tokens.rs:400–412`, `cmd/dashboard/src/agent/mcp.rs:377–385,445–466`; `docs/agent-api.md:21–38,62–70,288–301`. The source detail is `Authorize this agent with Hamster to continue.`; the hosted bot's quoted “Auth required” is not an inspected raw response.

## INV-35 — Partial hosted ChatGPT account-only observation

**Status: NOT RUN.** These related external observations establish a selected account-connector chat, one invitation email and later recipient acceptance, not all rule assertions. Supplied external artifacts: `local/reports/invite-live-run-chatgpt/report.md`, sections “Connector and approval”, “Full bot exchange”, “Email appearance and what the teammate is told” and “Lead's side and differences”; `local/reports/invite-acceptance-proof/report.md`, sections “Invited person's path (2026-11-11 UTC)”, “Emails: exactly two today, no additional mail during acceptance/SSO”, “Lead-side read-only check”, “Workspace identity and accessible surfaces” and “Lead's side, second attempt”. Relevant captures: ChatGPT `04-hamster-approval.png`, `05-connected-details.png`, `08-invite-exchange.png`, `12-expanded-exchange.png`, `email.txt`; acceptance `01-invitation-entry.png` through `14-workspace-first-screen.png`, `20-lead-team-member.png`, `21-lead-instance-access.png`, `email-01-invitation.txt` and `email-02-verification.txt`. These are external artifact identifiers, not portable repository links; no token, code or password is reproduced.

**Observation:** On 2026-11-11, ChatGPT used the newly authorized Hamster account dev connector alone as the selected connector for the invitation chat. Other workspace/test connectors remained installed and untouched; their presence is not evidence that the chat used them. The actual request named “my workspace”, not a workspace name; ChatGPT asked which workspace once, received “jeremiah”, and replied exactly `Invitation sent to jeremiah+invitegpt@tryhamster.com as a Member.` No raw tool arguments or result JSON were exposed. One invitation email was observed (ChatGPT report received timestamp 06:29:10 UTC; later acceptance report mail timestamp 06:29:09 UTC). A fresh signed-out browser then created the invited account, verified its email, signed in a second time, clicked Accept invitation once, Open instance and Continue with Hamster, and entered the workspace without a second acceptance or access request. Lead-side screenshots 20 and 21 show organization Member and instance Member. The second email was verification mail, not another invitation.

**Missing:** Deployed revision/client version, raw operation arguments/results, complete all-client trace, full before/after invitation/member/grant state and independent proof that unrelated access stayed unchanged. Only the account connector was selected for this chat; the report does not enumerate all hidden client activity or supply complete forbidden-effect evidence. Team/Access screenshots establish the visible post-acceptance Member rows, not the absence of other grants or pending records. The initial task's unnamed-workspace clarification is related INV-30 behavior, not a rerun of INV-35's exact named-Tessera Given/When. Neither the initial report's unaccepted checkpoint nor the later successful acceptance proves all INV-35 assertions or a full bot Eval PASS.

**Source contract:** Dashboard pin `5b0e3803f8823159969e310303fea710f09b6af1`, `cmd/dashboard/src/agent/mcp.rs:1317–1335`, `cmd/dashboard/src/agent/api.rs:735–755,972`, `docs/agent-api.md:303–324,382–385`, `web/src/pages/settings.tsx:269–330`; system pin `87c199819f6abd964a6469830bc8331b6bf044ec`, `apps/studio/server/src/system_mcp/server.rs:85–92`. Acceptance navigation informs INV-37 guidance but is not a run of that lead-side question.
