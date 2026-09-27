# Foundry and Local implementation

Foundry builds the system into Local. Local builds Hello, Calculator, and Notes
through durable branches, verified checkpoints, and digest-only promotion.
Cloud work is deferred. This file records observed progress, not inferred readiness.

## Current work

| Work | Owner | Status |
| --- | --- | --- |
| Scoped Compose installation and generated private configuration | compose_foundry | Installer and scoped configuration tested; registries and build/deploy daemons running for both installations |
| Branch integration, validated tree, Docker worker packaging | delivery_docker_branch | PR95 merged and 0.6.13 release verified; PR96 retry fix deployed; a concurrent-resume guard is being checked before 0.6.14 publication |
| Tree-equivalent merge promotion and Docker target | release_branch_compose | PR7 and PR8 merged; Release 0.1.3 native image deployed; 42 tests passed; WALGIT live race proof pending |
| Local Discover identity and artifact display | discover_local_identity | PR203 merged after all nine checks passed; PR205 isolates browser sessions by hostname and prepares 0.1.6; native build in progress |
| Three small Rust projects | rust_example_apps | All three independent WALGIT seeds and workspaces registered; real Discover submission and Hello agent changes/tests observed; Git sandbox commit boundary under repair |
| Native bootstrap, artifact receipts, full acceptance | Root | Publisher source/tree/platform/recipe identity verified; first Discover cold build 316s; both installations started; full acceptance pending |

## Acceptance sequence

1. Run focused product tests and contract checks.
2. Bootstrap native ARM64 artifacts once, with bounded caches and source receipts.
3. Start Foundry and Local with separate state, tokens, and scoped Docker daemons.
4. Prove deterministic branch validation, preview, merge, and promotion for each app.
5. Repeat with real agents and feedback in Discover for all three apps.
6. Have Foundry change and promote one system component into Local; rerun app acceptance.

Promotion never builds. The merge commit must contain the validated tree and refer
to the original artifact digest. Changed heads hold promotion. Deployment health,
lost-response reconciliation, project isolation, disk-pressure admission, and warm
build timing require observed receipts before this installation is called complete.

## Operational boundaries

Only owned Foundry/Local resources may be changed or cleaned. Existing Studio
containers remain untouched. Provider credentials remain outside tracked files and
are available only to authorized execution identities. No broad Docker pruning,
Cloud changes, AWS work, datastore migrations, HA, or recovery projects are included.

## Current artifacts and checks

Private state is under `/Users/andrew/.local/share/hamster-system/{foundry,local}`.
Credentials and source/model keys are not committed or printed. Existing Discover
model credentials were copied privately from its existing Kubernetes Secret using
CLI only; no cloud resources changed.

Foundry and Local each have a healthy build Docker daemon, deployment Docker daemon,
and responding registry. This is foundational readiness, not product readiness.
Discover and Runs native image receipts are in Foundry state. Source is Adam
`d8dc08394634cf2d879fe1f4c127f214943d9743`; the original cold build took 316.427s.
The publisher now binds recipe, target, and build arguments by hash to prevent
incorrect reuse at the same source commit.

System full checks passed, including Python, SDK race/vet, three Helm charts,
OpenTofu validation, and 18 contract schemas. Bridge race tests and vet passed.
Cross-service review corrected full-image digest signatures, preview public/internal
URLs, optional checkpoint retry identity, and Foundry/Local cookie separation.
Atomic smart HTTP promotion addresses the source-branch race; actual WALGIT parity
remains an acceptance gate.

Disk pressure was observed during native test compilation. Only disposable Horde
incremental caches and 130 old Adam Darwin incremental entries were removed;
compiled dependencies, binaries, runtime data, Studio containers, and Linux build
caches were preserved. No broad Docker prune occurred.

## Live startup checkpoint

Both installations now answer Discover, Runs, Deliver bridge, Release, Signals,
WALGIT, ClickHouse, and registry health checks. Local token login and cookie-based
session checks passed for both scopes. This does not establish application delivery.
WALGIT startup exposed entrypoint and image environment cache-path overrides;
both are corrected in the installation template. Foundry repository creation and
saved branch-policy verification passed after the fix.

Native receipts include WALGIT (190.553s), Signals (12.088s), bridge (21.693s),
accepted Release (5.516s with warmed compilation), and Deliver 0.6.13 (35.601s).
The scheduler's canonical project IDs are UUIDs. Generated cross-module grants
are being aligned with an explicit UUID5 map; Git paths and project display names
remain Hello, Calculator, and Notes. Signed checkpoint identity is never rewritten.

Account enrollment, project seeding, and a real Discover model conversation are
verified. Hello's agent changed the greeting and passed six tests, but its commit
was blocked because Git worktree metadata lies outside the writable checkout.
The Run remains on its original branch; it has not produced an accepted artifact.
Namespace, scoped Git authentication, and dependency resumption failures discovered
before this point have been repaired and exercised by the same Run.

Browser cookies ignore port numbers. Discover's new local browser origins are
`foundry.localhost` and `local.localhost`, with host-only cookies; application
previews remain on `127.0.0.1`. The source fix passed review and tests, but live
cookie isolation awaits deployment. Bearer-token cross-installation and project
Git authorization denial probes have passed.

Docker execution is trusted within each installation. Projects have separate
grants and application volumes, but agents share the controller's workspace
filesystem. This is not an untrusted multi-tenant filesystem boundary.

Outstanding acceptance: committed agent iteration and feedback revisions;
signed previews and same-digest promotion; WALGIT atomic races and retry/health
failures; live browser cookie isolation; cold/warm application timings; Foundry
component promotion and the subsequent Local suite. Signals already records
observed stages and failures. No completion claim is made for the remaining gates.
