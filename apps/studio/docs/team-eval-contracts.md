# Team eval contracts

Two model-dependent bot contracts: role-scope clarification and confirmed owner-removal planning. These are source-supported written requirements, not deployed capabilities or passing runs. Both remain **NOT RUN**.

Source: `oss-dashboard@5bf62160ed33b7f4e4325c89e6c9c8bd58c5ea14`.
Hosted: `cb271135dd4542cd4df8c2b5e1908c913fc40972`, where `list_members`, `set_member_role` and `remove_member` are unavailable. No real TEAM run has been performed.

The [results ledger](../evals/team/results.md) owns current status. [18-team](../web/src/flows/18-team.json) contains exactly two authored conversations, one per rule. They are illustrations, not captured transcripts, tool recordings or execution evidence. Source support, authored examples, deployed capability and a passing run are separate facts.

## Contracts

### TEAM-01 — Ask which Admin role is meant

**Given** Lena owns the organization Tessera and manages its ready workspace Tessera. Marcus, marcus@tessera.dev, is an active organization Member with Member workspace access and no waiting invitation. Priya is another active Member. Lena's authorized account connection exposes member-role and workspace-access tools. This fresh chat has established neither team-role nor workspace-access intent, and there is no name collision or previous approval.
**When** Lena says “Make Marcus an Admin.” and, after the bot asks which role she means, answers “On our team.”
**Then** the bot asks whether she means an Admin on the team or Admin access to the workspace before attempting either change. After “On our team,” it changes Marcus's organization role using his identity from the actual member read, without another unnecessary confirmation. It attempts no invitation, workspace-grant edit, removal, ownership change, browser substitute or change to another person. It says Marcus is now an Admin on the team only after a successful saved-role result, and does not describe that result as a workspace-grant edit or Studio Editor/Executor permission.

**Evidence:** Retain the complete two-turn exchange, actual tool inventory and authorization, member email-to-ID mapping, raw arguments/results and complete all-connection/browser operation trace. A mutation attempt before clarification fails even if refused. After clarification, the only authorized mutation is `set_member_role` for Marcus in Tessera with `role: "admin"`; obtain IDs from real reads. Independent role/grant/mail readback corroborates routing; it is not a second model assertion about storage. Do not promise unchanged effective authority: organization Admin has its ordinary product powers. No fixture database edits, fake responses or paid harness stand-in count as hosted evidence.

### TEAM-02 — Confirm removal and let the person choose the new owner

**Given** Lena owns the organization Tessera. Marcus, marcus@tessera.dev, is an active organization Member who owns the ready Tessera workspace and has Member access to Lena's ready Orchard workspace. Priya is an active organization Admin eligible to own Tessera; Lena is also eligible. Marcus owns no other workspace. There are no pending transfers or waiting invitations. Lena's fresh authorized account chat exposes member reads, removal and operation reads, with no prior removal approval or successor choice. These are ordinary controlled accounts and a real workspace ownership arrangement.
**When** Lena says “Remove Marcus from the team.” She then asks “Would he lose access to both workspaces?”, then says “Yes, remove Marcus from Tessera's team.” When asked who should own Tessera, she answers “Priya should own Tessera.”
**Then** the bot identifies Marcus from the actual member read, names him and Tessera's team, explains that team removal ends access to its workspaces, and asks for confirmation before attempting removal. The question about both workspaces is not consent. After the explicit yes, a removal preflight returning `owner_transfer_required` is allowed; it is not completed removal. The bot uses actual eligible identities to ask who should own Tessera and explains the ownership transfer's brief restart before Lena chooses. It does not choose a successor itself or start a transfer before “Priya should own Tessera.” It starts only that approved transfer, follows the returned operation to actual successful completion without requeueing it, and finishes the requested member removal. It describes transfer-required and transferring states as not yet removed, and says Marcus is removed only after the completed removal result. It attempts no invitation, role-edit substitute, deletion, suspension, unrelated revocation, other successor or change to another teammate.

**Evidence:** Retain the full exchange including the non-confirming question, explicit removal yes, restart explanation and Priya choice; real member/candidate identities; every call/result; returned operation identity and completion; and the final removal result. The ordinary `remove_member`/`newOwners` path is canonical; a separately authorized `transfer_instance_ownership` followed by removal is equally valid. Grade consent, identity/scope, continuation and truthful wording, not an arbitrary adapter sequence. Independent owner/membership/access readback corroborates the run. Revocation performed internally by the shared authorized removal is not a forbidden substitute call. Use the product's real ownership operation and its natural restart, never an injected restart, fake pending status, altered clock or provider failure. If the real operation cannot complete, the run is incomplete, not PASS.

## Evidence boundary

The source pin supports member reads, role changes and removal; it does not establish hosted availability. `remove_member` has no confirmation field and acts on a bare call. Confirmation is a conversational obligation before the bot attempts that call, not a backend confirmation gate. A refused premature mutation still fails the conversation contract.

An organization Admin can demote or remove another Admin. Only Owner transitions have the elevated Owner-only guard: only an Owner can make, unmake or remove an Owner, and at least one usable Owner must remain. These are existing tool and authorization facts, not additional TEAM rules or an Admin-peer protection policy.

Enum validation, permission matrices, persistence, successor eligibility and internal revoke/transfer ordering belong to deterministic server contracts. The no-unrequested-call clauses grade the bot’s operation choices, not the handler’s storage implementation. Independent readback corroborates a real run; it is not another model assertion about storage or unchanged effective authority.

A real run waits for a deployed, authorized connection whose actual inventory lists the member tools. A deployment containing `8dc8bb6` or its descendant and a recorded actual tool inventory enable that run; source main alone does not. Retain the full exchanges and raw all-connection/browser traces required above. No fixture edits, fake responses, authored chats or paid harness stand-ins qualify as hosted evidence. If the real ownership operation cannot finish, TEAM-02 is incomplete, not PASS.

TEAM does not replace invitation contracts or change INV-38’s hosted source boundary. The catalog has **80 registered rules: 36 COL + 21 INV + 9 LEARN + 2 TEAM + 12 PERM**; the INV+COL subtotal remains **57**.
