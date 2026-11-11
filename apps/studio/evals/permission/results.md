# Permission eval evidence

**No model-backed runs have been performed. All seven scenarios are NOT RUN.** Real runs cost money and require an authorized live stack. Catalog and browser checks only verify how the contracts are displayed.

The [contracts](../../docs/permission-eval-contracts.md) describe the intended outcomes and the evidence a run must retain. Keep the conversation, the calls and their results, independent reads of the resulting state and a valid permission-denial probe under the same person's identity. A bot's refusal alone does not prove the product enforces the boundary.

## Scenario checklist

| Rule | Status | Evidence / next proof |
| --- | --- | --- |
| PERM-01 | NOT RUN | Retain the saved access grant, the refused knowledge change and the unchanged guidance. |
| PERM-02 | NOT RUN | Retain the knowledge answer, the refused comment and the unchanged thread. |
| PERM-03 | NOT RUN | Retain the saved comment, the refused title change and the unchanged title. |
| PERM-04 | NOT RUN | Retain the new run, its actual state and the refused title change. |
| PERM-05 | NOT RUN | Retain the completed release, the refused retry and the absence of a new run. |
| PERM-06 | NOT RUN | Retain Lee's saved role, the refused ownership change and the unchanged ownership. |
| PERM-07 | NOT RUN | Retain the activity records and the refused billing read without financial disclosure. |

## Source coverage, not conversation results

The [permission-item coverage inventory](../../docs/permission-eval-contracts.md#permission-item-coverage-inventory) retains both literal tables: **`postgres_builtin_role_definitions`** checks 8×14 = **112 organization-root cells** and seven project-local roles × fourteen actions × project/child/sibling = **294 project-local cells**, each through Rust and SQL. The account 4×7 = **28-cell** oracle is oss-dashboard **`policy::tests::all_account_role_actions_match_the_approved_matrix`**, `cmd/dashboard/src/policy.rs`, commit **`ab7b350d334bdaea35801d1fbda3c78b395ab750`**, on main as of **`b0b280fa0463741050c41f250c7c0fd20e862586`**; this is a pinned source reference, not a pending prerequisite or deployment claim.

The contracts name separate discovery, invitation, billing, member-guard and day-one admission proofs. The test `postgres_ordered_delivery_and_authorized_recovery` covers retries with project-local grants. [Covered elsewhere](../../docs/permission-eval-contracts.md#covered-elsewhere) points to the five cases already defined in other families. [What has to become true](../../docs/permission-eval-contracts.md#what-has-to-become-true) names the product work needed for comments and releases. No deterministic tests are reported as executed here.
