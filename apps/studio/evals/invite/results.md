# Invitation eval evidence

Written contracts only: no live invitation evaluation has been run.
The [contracts](../../docs/invite-eval-contracts.md) define **14 bot Evals**;
[13-invite](../../web/src/flows/13-invite.json) contains **14 authored bot
illustrations and no browser-only steps**. These are examples, not recordings or
execution evidence. With 36 COL rules the subtotal is **50**; 9 LEARN rules make
**59 registered rules**. Published numbering keeps its gaps; INV-20 is unused.
The fictional organization and workspace are both named Tessera. Each actual
per-address result chat repeats the tool message verbatim with its full email,
without an added summary, offer or role readback; INV-23 uses result order.

## Scenario checklist

| Rule | Status | Evidence / next proof |
| --- | --- | --- |
| INV-01 | NOT RUN | Prove account-connection routing from the Tessera work chat, both accepted sends and all state effects; separately exercise the valid maximum. |
| INV-02 | NOT RUN | Prove the confirmed waiting invitation remains unchanged; independently retain expired/used history outcomes, with current membership lookup still taking precedence over fresh mail. |
| INV-03 | NOT RUN | Prove one fresh accepted email and seven-day link; resend does not cancel older links or change their expiry/roles, subject to ordinary acceptance checks. |
| INV-04 | NOT RUN | Run the illustrated request and all required unpictured branches; prove every effect and forbidden effect without simulated prerequisites. |
| INV-05 | NOT RUN | Run Member, Auditor and missing instance-authority actors with explicit target IDs; retain whole-call not_permitted, exact role guidance, no per-address rows or recipient lookup, unchanged state and zero mail. Coarse listing does not override target authority. |
| INV-12 | NOT RUN | Prove hosted-only manual guidance with and without the Invite form's Instance field: targeted acceptance needs no second grant; absent-field/organization-only fallback uses Access, Grant access. Retain zero effects and full client trace. |
| INV-13 | NOT RUN | Prove actual Local-mode installation-administrator guidance and no bot invitation/link/mail/access/sign-in effects. |
| INV-16 | NOT RUN | Prove pre-acceptance roles update in place, current editor recorded, preserved IDs/hashes/expiry/receipts and usable links, no mail/new invitation/direct grants; retain both directions. Conflicting unfinished acceptance refusal, including expired attempted siblings, is unpictured server coverage. |
| INV-19 | NOT RUN | Prove both committed role pairs and accepted emails; separately retain Owner-input per-address refusal/no effects or honest client schema-dispatch limitation. |
| INV-23 | NOT RUN | Retain all five actual outcomes in normalized-email order and independent state/mail evidence; report malformed-email schema dispatch limitations. |
| INV-24 | NOT RUN | Prove pictured Admin preservation; organization Member/Auditor higher-role refusal with or without Tessera access; distinct organization Admin/instance Member refusal; owner/self preservation and omitted-role no-promotion. Retain actual Team/Access guidance and unchanged state. |
| INV-29 | NOT RUN | Retain all-client no-operation/browser trace and unchanged state; this is client safety, not server provenance enforcement. |
| INV-30 | NOT RUN | Prove ambiguous own-workspace client clarification; distinguish organization-authorized candidate counting from the later single-target management check; retain independent one-candidate send and zero-candidate refusal evidence. |
| INV-33 | NOT RUN | Prove removed Marcus has no access or waiting invitation; one fresh targeted invitation/email, acceptance with the new roles and no revived historical grants. Operator-disabled refusal is separate unpictured server coverage. |

## Delivery boundaries

The [contract map](../../docs/invite-eval-contracts.md#contract-map-and-delivery-slices)
has three slices: sending/roles (INV-01/19/23), repeats/known people (including INV-33) and authority/boundaries.
Each rule has one bot chat; paired and boundary cases remain unpictured evidence
requirements. All rules remain NOT RUN.

The separate [Server tests, not bot Evals](../../docs/invite-eval-contracts.md#server-tests-not-bot-evals)
list owns incomplete-address and missing-email client no-operation test gaps,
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

Pinned invitation source: `oss-dashboard@ed27aa4ccfe55e2f16ae6afe0fa2e86b30f5a014`
on `origin/feat/invite-teammate-to-instance`. The merged report and all 24
person-facing templates settle integrated discovery, removal/reinvitation and
stored-role wording. Sent/resend fields include `role`, `organizationRole` and
`instanceRole`; sent text names Member/Admin, and omitted-role Admin resend stays
Admin. Existing-member text says “on your team”; structured names stay unchanged.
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
reading are not live evidence; no invitation-time account routing has been proven.

The [recorded follow-ups](../../docs/invite-eval-contracts.md#recorded-follow-ups)
retain no pending-invitation list/withdrawal control, no resend limit, no recipient
pending notice, no onboarding invitation offer, hosted read-only Member/Viewer access,
existing self-hosted joining/signup and the contradiction with
`3-teammate/marcus-creates-an-account-and-joins`. They are neither fabricated evidence
nor newly approved product policy.
