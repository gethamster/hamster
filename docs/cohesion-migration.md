# Cohesive System migration

System baseline: `4910c5777a000e479b95ad71ad4d3783fc9f5fbb`.
Studio import: Foundry `6a7f76f2fb5d143ec1d36aa9a6c1d3ead63a4962`, plus the two-file settings layout patch from `d216d79d846704c212836d45e9e1b0efe5697f78`.
Native import: system-agent `62601a176a335d035f9fa537f653cb21370d4153`.
Application import inventories record original and transformed file hashes. Run `python3 scripts/verify-imports.py` to audit this migration snapshot; subsequent authored changes belong to System.

| Previous source | Canonical owner |
| --- | --- |
| Foundry web, backend, migrations, tests | `apps/studio/web`, `apps/studio/server` |
| system-agent authored application and native packaging | `apps/agent` |
| System main, local commands, help | `apps/cli` |
| System installation library and package tests | `packages/system` |
| Bridge, worker/admission binaries, worker overlay | `delivery` |
| Dedicated ClickHouse/ClickStack and SDK canary | `signals` |
| Shared provisioning | `foundations/infra` |
| Component catalogs, installation examples | `distribution` |
| Compose/Helm deployment inputs | Six modules and shared `distribution` assembly inputs |

Compose baseline equality and Helm baseline file hashes are regression evidence in the package tests. Generated resources are embedded, exported with `system resources export`, and packaged into the distribution. Runtime state and installation identities stay unchanged. The dashboard prototype and static host have been removed; Studio owns the web workspace.

The integrated candidate must pass the root checks, Studio PostgreSQL/browser qualification, native package qualification, and distribution artifact verification. Local cutover follows isolated qualification, then Foundry, then Local; preserve previous artifacts and state. The original repair journey remains a recorded handoff gate, rather than a fabricated completion. Relocation notices and repository archival follow successful cutover. Public launch, desktop, cloud rollout, schema redesign, and unrelated upgrades are deferred.

## Integrated qualification

The root `./scripts/check.sh --qualify` passed with isolated PostgreSQL/browser configuration. Studio passed 29 supported PostgreSQL cases, its 224 frontend tests, authenticated browser/document persistence and concurrent-edit checks, immutable review/revocation checks, and restart recovery. The staged external decision challenge lifecycle also passed. The native application passed source/package tests, Rust tests, strict Clippy, compiled snapshot verification, and launch from an unrelated directory. Slack/email integration remains deferred; the exact Slack outreach fixture is excluded from supported qualification.

Twelve assembly regressions prove both Compose profiles retain their baseline values and the Helm chart retains its complete file set and bytes. New assembly logic measured 93.89% line coverage. Scoped review found and corrected the historical bridge build-profile path and native release archive-verification mismatch.

The migrated Studio backend admitted the original approved finding. A bounded human continuation submitted repair feedback to the same Run; the revised preview passed actual negative-number behavior and source/image checks. Fresh owner UI acceptance succeeded and canonical Releases readback reported promotion succeeded. The original scheduled attempt exhausted its model budget and remains recorded separately; it is not relabeled successful.
