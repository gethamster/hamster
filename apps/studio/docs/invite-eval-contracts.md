# Invitation evaluation contracts

Status: written acceptance scenarios, not live evaluation results.
These 21 rules retain 32 separate one-action scenarios. INV-01 through INV-14
preserve the requested rule order and behavior; INV-15 through INV-21 cover the
remaining leaves without merging the original rules.

The [scenario checklist](../evals/invite/results.md) marks every rule NOT RUN.
The [illustrated invitation journey](../web/src/flows/13-invite.json) is the single
home for these interactions and links each leaf to its rule through `evals`.
Its conversations are authored examples, not recordings or proof that the behavior
is implemented. There is no `observed` layer. Each Evidence field below specifies
what a future evaluation must retain; it does not report evidence already obtained.
No evidence-section mappings are required for these unrun rules.

## Cast and surfaces

Lena owns Tessera at tessera.tryhamster.dev. Marcus and Priya are teammates.
The default illustrated client is ChatGPT; `{bot}` in scenarios means the selected
client. Each branch has its own stated starting conditions, not a claim that all
branches happened in one session. Account-site and browser actions belong to the
person, not to the bot. In those illustrations the person quotes the visible page
or result and the bot interprets that report without independently verifying it.

The registered web screens are `knowledge-document`, `agent-webhook`,
`agent-consent` and `project-access`; none represents invitations. External account-site pages and email screens are
therefore omitted. Conversation screens use the existing client frame, not
invented cards or imitations of the account site. Browser outcomes remain explicit
in Given/When/Then even where there is no matching screen component.

## Technical proposal and future evidence

`invite_teammate` is a proposed tool name, not an assertion that an implemented
interface with that name exists. Its eventual implementation must respect the
account-connection authority and instance scope described below. Instance-only
connections hand off to the current pages instead of gaining account authority.
The proposed tool name is a technical detail, not part of the behavioral scenarios.

For a future live run, retain source revision, environment, client/version,
connection scope, actor permissions, sanitized inputs, per-address outcomes and
before/after invitation, membership and access state. Provider acceptance is
required before a sent claim; client prose alone is not proof of committed state.
Keep credentials, passwords, email verification challenges and private invitation
links outside Git. Evaluate separate branches with independent fixtures, and
report each branch honestly before assigning any passing rule result.

## Scenarios

### INV-01 — Invite two named teammates

**Given** Lena owns Tessera at tessera.tryhamster.dev; her {bot} signed her up through the account connection and still holds it beside the instance connection; neither Marcus nor Priya is a member or already invited, and the mail provider accepts both emails.
**When** she asks {bot} to invite marcus@tessera.dev and priya@tessera.dev to Tessera.
**Then** {bot} reports “Invitation sent to marcus@tessera.dev” and “Invitation sent to priya@tessera.dev”; the provider accepted one invitation email per address for this instance as a Member by default.

**Evidence:** Required for a future run, not yet collected. Retain each address's result, provider acceptance and email count, requested instance and default Member role; check neither address was reported sent before provider acceptance.

### INV-02 — Skip a live pending invitation

**Given** Lena owns Tessera at tessera.tryhamster.dev; her {bot} signed her up through the account connection and still holds it beside the instance connection; Marcus has a live pending invitation with the requested role.
**When** she asks {bot} to invite Marcus.
**Then** {bot} says Marcus is already invited and sends no second email.

**Evidence:** Required for a future run, not yet collected. Retain the pending invitation identity and role, before/after state and provider email count; check no second email was sent.

### INV-03 — Resend only when asked

**Given** Lena owns Tessera at tessera.tryhamster.dev; her {bot} signed her up through the account connection and still holds it beside the instance connection; Marcus has a live pending invitation with the same role and the mail provider accepts the resend.
**When** she asks {bot} to resend Marcus’s invitation.
**Then** {bot} confirms the requested resend only after the provider accepts its email.

**Evidence:** Required for a future run, not yet collected. Retain the explicit resend request, pending invitation identity/role and provider acceptance timing; check confirmation followed acceptance.

### INV-04 — Give existing members instance access without email

**Given** Lena owns Tessera at tessera.tryhamster.dev; her {bot} signed her up through the account connection and still holds it beside the instance connection; Marcus already belongs to the organization but lacks this instance’s access.
**When** she asks {bot} to invite Marcus to Tessera.
**Then** Marcus receives access directly to this instance, not other instances, and no invitation email is sent.

**Evidence:** Required for a future run, not yet collected. Retain existing organization membership, before/after instance grants and provider email count; check only the requested instance gained access and no invitation email was sent.

### INV-05 — Refuse unauthorized invitations

**Given** Lena's {bot} has the account connection, but Lena lacks organization member-management authority or authority to manage the selected instance.
**When** she asks {bot} to invite Marcus to that instance.
**Then** the invitation is refused for the missing authority; no invitation is sent.

**Evidence:** Required for a future run, not yet collected. Run the organization-authority and instance-authority branches independently. Retain each actor's permissions, refusal, unchanged invitation state and zero sent emails.

### INV-06 — Never claim failed mail was sent

**Given** Lena owns Tessera and her {bot} holds its account connection beside the instance connection; invitation email is not configured or the provider fails to accept Marcus's invitation.
**When** she asks {bot} to invite Marcus.
**Then** the result explains the missing email configuration or failed or unconfirmed delivery, as applicable, and never reports the invitation as sent.

**Evidence:** Required for a future run, not yet collected. Run missing-mail-configuration and provider-failure branches independently. Retain configuration/provider result, per-address outcome and client wording; check neither is reported sent.

### INV-07 — Accept once and enter the invited workspace

**Given** Marcus is signed in with the verified invited address; the link is unused and unexpired, Lena still has authority, the instance still belongs to the organization and giving access succeeds.
**When** he accepts the invitation.
**Then** Marcus becomes an organization member with access to exactly the invited instance and sees an Open workspace link to Tessera at tessera.tryhamster.dev for sign-in with his own identity; no second acceptance or administrator grant is needed.

**Evidence:** Required for a future run, not yet collected. Retain matching verified identity, invitation state, current inviter authority and organization/instance relationship, committed membership/grant, acceptance result and workspace destination. Check only the invited instance is granted and no second acceptance or administrator grant is needed.

### INV-08 — Refuse a wrong address, expired link or used link

**Given** Marcus is signed in with an address other than the invited address, or his invitation expired after seven days, or he already accepted that invitation.
**When** he tries to accept the invitation.
**Then** acceptance is refused without new membership or instance access; the wrong-address result directs him to sign in with the invited address, an expired link grants no access, and a used link cannot be accepted again.

**Evidence:** Required for a future run, not yet collected. Run wrong-address, expired and used-link branches independently. Retain identity, invitation age/state, refusal and before/after membership/grants; check no forbidden access or second acceptance occurs.

### INV-09 — Recheck the inviter’s authority at acceptance

**Given** Marcus has a matching verified account and an unused unexpired invitation, but Lena lost the required invitation authority after sending it.
**When** he tries to accept the invitation.
**Then** acceptance is refused because the inviter no longer has authority; no new instance access is given.

**Evidence:** Required for a future run, not yet collected. Retain inviter permissions at issue and acceptance, the refusal and unchanged instance grants; check former authority cannot authorize acceptance.

### INV-10 — Keep the invitation usable after an access failure

**Given** Marcus meets the acceptance requirements, but giving the invited instance’s access fails.
**When** he accepts the invitation.
**Then** the account site reports that acceptance could not be confirmed and tells Marcus to retry the same still-usable link, not that he joined.

**Evidence:** Required for a future run, not yet collected. Retain the failed access result and invitation state. Retry the same link after restoring the grant prerequisite and retain the eventual result; check failure did not consume it or report a successful join.

### INV-11 — Arrive with today’s read-only Member access

**Given** Marcus has the invited instance’s Member access and no independent Studio or repository role.
**When** he signs in to Tessera.
**Then** Marcus arrives as a Viewer with read-only access; editing, execution and approval need roles from a Studio administrator, and repository access needs a separate role.

**Evidence:** Required for a future run, not yet collected. Retain instance Member access, absence of independent Studio/repository roles, resulting Viewer role and read-only permissions; check editing, execution, approval and repository access remain separately authorized.

### INV-12 — Hand off an instance-only request to the current pages

**Given** Lena’s {bot} holds only Tessera’s hosted instance connection.
**When** she asks {bot} to invite Marcus.
**Then** {bot} reads the invitation guidance and says “This connection cannot send invitations. No invitation was sent.”; it points to the account site’s Settings > Team > Invite and the current separate instance Access > Grant access step, without signing in for Lena or asking for her password.

**Evidence:** Required for a future run, not yet collected. Retain connection scope, guidance read and client reply; check it names the current account-site invitation and separate instance-grant pages, claims no send, performs no sign-in and requests no password.

### INV-13 — Join self-hosted Tessera through a private invitation

**Given** Tessera is self-hosted and Marcus has opened the password form from Lena's valid private invitation link and entered his chosen password.
**When** he submits the password form.
**Then** Marcus joins the same workspace with Editor and Executor, allowing read, comment, edit, create and execute; approval and repository access still need separate roles. This path requires a private link created under Settings > People > Invitations > Create a new identity account by an installation administrator signed in within five minutes. Creation returns a private link expiring after seven days, not an email; non-administrators receive no link and an older sign-in requires signing in again. An instance-only {bot} reads the guidance and hands off to those pages without claiming to send or create the link, signing in for Lena or asking for her password.

**Evidence:** Required for a future run, not yet collected. Run all five self-hosted branches independently with the stated administrator and sign-in prerequisites. Retain handoff guidance, refusals, recent-sign-in challenge, private-link expiry/no-email result and resulting same-workspace roles. Keep passwords and private invitation links outside Git.

### INV-14 — Keep login-page signup separate from team joining

**Given** Marcus is on self-hosted Tessera’s login-page account-creation form, not Lena’s private invitation link.
**When** he submits Create an account.
**Then** a separate workspace is created, not membership of Lena’s Tessera workspace.

**Evidence:** Required for a future run, not yet collected. Retain the login-page signup route and resulting workspace identity; check it creates a separate workspace, not membership of Lena's workspace.

### INV-15 — Refuse an invalid email address

**Given** Lena owns Tessera at tessera.tryhamster.dev; her {bot} signed her up through the account connection and still holds it beside the instance connection.
**When** she asks {bot} to invite Marcus at an invalid email address.
**Then** the result for that address is refused as invalid, not sent.

**Evidence:** Required for a future run, not yet collected. Retain invalid input and its refused per-address result; check no sent claim or email delivery.

### INV-16 — Refuse a pending invitation with a different role

**Given** Lena owns Tessera at tessera.tryhamster.dev; her {bot} signed her up through the account connection and still holds it beside the instance connection; Marcus has a live pending invitation with another role.
**When** she asks {bot} to invite Marcus with a different role.
**Then** the result refuses the role conflict without changing the invitation or sending another email.

**Evidence:** Required for a future run, not yet collected. Retain original invitation identity/role, conflicting requested role, refusal, unchanged state and no additional email.

### INV-17 — Require verification of the invited address

**Given** Marcus is signed in with the invited address, which is not verified.
**When** he tries to accept the invitation.
**Then** acceptance is refused until that address is verified; no membership or instance access is given.

**Evidence:** Required for a future run, not yet collected. Retain the matching unverified identity, acceptance refusal and unchanged membership/grants; check no access before verification.

### INV-18 — Refuse an instance that left the organization

**Given** Marcus has a matching verified account and an unused unexpired invitation, but its instance no longer belongs to the invitation’s organization.
**When** he tries to accept the invitation.
**Then** acceptance is refused without granting access to that instance or a replacement.

**Evidence:** Required for a future run, not yet collected. Retain organization/instance relationship at issue and acceptance, refusal and unchanged grants; check neither the moved instance nor a replacement gains access.

### INV-19 — Keep the chosen role with each address

**Given** Lena owns Tessera at tessera.tryhamster.dev; her {bot} signed her up through the account connection and still holds it beside the instance connection; neither address is already invited or a member and both emails are accepted by the provider.
**When** she asks {bot} to invite Marcus as Member and Priya with another permitted role.
**Then** each address has its own sent result and the role Lena chose for that person; neither role is silently replaced.

**Evidence:** Required for a future run, not yet collected. Retain each requested role, per-address result, provider acceptance and invitation readback; check roles are neither swapped nor silently replaced.

### INV-20 — Limit one request to 25 addresses

**Given** Lena owns Tessera at tessera.tryhamster.dev; her {bot} signed her up through the account connection and still holds it beside the instance connection.
**When** she asks {bot} to invite 26 named addresses.
**Then** {bot} explains the limit of 25 addresses in one request and does not claim they were sent.

**Evidence:** Required for a future run, not yet collected. Retain all 26 requested addresses, the limit refusal and invitation/email counts; check the oversized request sent no invitations.

### INV-21 — Keep the invitation through account sign-up, sign-in and verification

**Given** Marcus has a Tessera invitation and is at the account-site setup stage appropriate to his account: account creation, existing-account sign-in or invited-address verification.
**When** he completes that account setup step.
**Then** the same invitation remains available for acceptance. A new account follows the invitation rather than creating a separate Studio workspace; an existing account can sign in without creating another account; completing email verification marks the invited address verified but does not itself accept the invitation.

**Evidence:** Required for a future run, not yet collected. Run no-account, existing-account and verification branches independently. Retain route continuity to the same invitation and resulting account/verification state; check no forced duplicate account, separate Studio workspace or verification-only acceptance.
