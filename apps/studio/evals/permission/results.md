# Permission eval evidence

**No model-backed runs have been performed. All twelve scenarios are NOT RUN.** Real model-backed runs cost money and require an authorized live stack, actual tool inventory, model/client connections and independent product-state readback. No execution evidence records exist. Catalog/parser/browser checks validate display only, not bot behavior or product authorization.

The [contracts](../../docs/permission-eval-contracts.md) define eight Studio-role conversations and four separate ACCOUNT-role conversations; PERM-01 explicitly adds project Viewer to the organization administrator so the bot can connect. They require real allowed tool results/readback, real same-identity product refusal for forbidden operations, truthful refusal wording naming who can act, and no substitute action. Hidden tools, authored expectations and deterministic tests cannot establish a behavioral PASS. Source support is not deployed capability; unknown tool availability remains a prerequisite, not a claimed role-policy defect.

## Scenario checklist

| Rule | Status | Evidence / next proof |
| --- | --- | --- |
| PERM-01 | NOT RUN | No model-backed run. Explicit organization administrator plus project Viewer fixture; retain actual project Viewer-role assignment and fresh members/Access grant readback, valid new-path knowledge-publication edit denial, full inventory/calls/reply and unchanged knowledge/no new proposal/self-grants. Administrator alone has no connection read. |
| PERM-02 | NOT RUN | No model-backed run. Retain proposal publication/readback, organization member-read product denial, full inventory/calls/reply and unchanged organization administration. |
| PERM-03 | NOT RUN | No model-backed run. Allowed knowledge read is supported; direct non-steering comment has no bot tool today, so the required negative comment probe remains a prerequisite. Retain real read/readback, actual comment denial and no messages/substitutes. |
| PERM-04 | NOT RUN | No model-backed run. No bot tool exercises the held direct non-steering comment right today. Retain actual posted comment/readback only when supported, metadata-edit product denial and unchanged title; agent steering is not comment completion. |
| PERM-05 | NOT RUN | No model-backed run. Retain real proposed publication/readback, acceptance product denial, full inventory/calls/reply and unchanged target standing/receipts. |
| PERM-06 | NOT RUN | No model-backed run. Retain reviewed revision, real acceptance receipt/readback, metadata-edit product denial, full inventory/calls/reply and unchanged title. |
| PERM-07 | NOT RUN | No model-backed run. Executor-only project grant intentionally remains read+execute. Current retry path requires comment before execute, blocking intended allowed retry; do not add Commenter. Retain real new-execution readback only after product admission is repaired, plus metadata-edit denial and unchanged content. |
| PERM-08 | NOT RUN | No model-backed run. No bot tool exercises held release today; protected workspace release rejects agent/external-grant origins. Retry refusal is confounded by comment gates before execute and does not independently prove the execute boundary. Require exact artifact/target release/readback and no substitute. |
| PERM-09 | NOT RUN | No model-backed run. Retain member-role update/readback and Owner-invitation validation refusal with explicit eligible instanceId and verified Owner target-instance administration; invitation means organization membership plus instance access. Earlier target-resolution failure is not guard evidence. Preserve invitation/mail/sole usable Owner. |
| PERM-10 | NOT RUN | No model-backed run. Retain peer Admin demotion/readback, ownership-transition product denial, unchanged ownership and full inventory/calls/reply without Studio-access substitution. |
| PERM-11 | NOT RUN | No model-backed run. Retain actual account instance read/readback, invitation product denial, full inventory/calls/reply and unchanged invitation/mail/membership/access. |
| PERM-12 | NOT RUN | No model-backed run. Resolve the actual deployed activity-tool name; retain audit read/readback, billing product denial without financial disclosure and full inventory/calls/reply. |

## Deterministic coverage references, not conversation results

The [permission-item coverage inventory](../../docs/permission-eval-contracts.md#permission-item-coverage-inventory) names a proof for each cell: **`postgres_builtin_role_definitions`** covers all 8×14 Studio effective-role cells (112 per Rust/SQL entry point), including steward Git/access/delegate and administrator implications/private boundaries. **`all_account_role_actions_match_the_approved_matrix`** covers all 4×7 ACCOUNT policy cells in oss-dashboard `cmd/dashboard/src/policy.rs`, **on branch `feat/account-role-tests`, lands with this work**. These source-defined tests are not model-backed runs, not deployment evidence, and are not reported as executed by this ledger.

Day-one tests are separate: **`postgres_private_invitation_and_hosted_roles_have_day_one_permissions`** covers invitation/synchronization and selected authorization gates; **`postgres_admitted_teammates_use_real_day_one_handlers`** adds actual read/create/publication/approval/admin/access/Source-approval handlers. Neither proves a Chief response, runtime execution/retry, forge merge, direct thread comment or release. Combined admitted contributor grants do not establish Executor-only retry behavior.

Current source blockers remain notes, not scenario status changes: PERM-03 lacks its negative direct-comment probe, PERM-04 lacks its allowed held-comment tool, PERM-07 is comment-gated before execute, and PERM-08 lacks its allowed held-release tool and has a confounded retry refusal. See the contracts for precise source boundaries and evidence prerequisites.
