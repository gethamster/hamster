# Foundry and Local implementation

Foundry builds the system into Local. Local builds Hello, Calculator, and Notes
through durable branches, verified checkpoints, and digest-only promotion.
Cloud work is deferred. This file records observed progress, not inferred readiness.

## Current work

The native setup migration shipped in System PR49 and PR50 and Horde 0.6.19.
System's browser pipeline packaging and fault fixtures are merged in
[PR51](https://github.com/gethamster/system/pull/51) and
[PR52](https://github.com/gethamster/system/pull/52). Both installations now run the
qualified Horde 0.6.28 native overlay:
`localhost:17350/system/deliver-feedback-tools-0628@sha256:a3bdabe42db9c21e63f1c14ddc854177b9d0b8bae9a12405dcd8aec88792dc23`.
Both installations run Discover 0.1.10 at
`localhost:17350/system/discover-browser-0110@sha256:ca2c315813cd8c93fafd70b32ea2975c1c9d2e50ea01f04973827a7e41876091`
and Runs 0.1.7 at
`sha256:190037f9d24bed2a81dd29bfdd416ee56d589054985122cb1a9fc01b66000c7f`.
All eight health endpoints passed in each installation after quiescent upgrades.
Foundry retains two worker slots and Local one. Fresh stopped-writer backups
preserve existing application data and installation configuration. Local's
Delivery database migrated from schema 9 to 11; Foundry remains at schema 11.
Earlier entries below preserve acceptance and blocker history, rather than
reporting the current installation.

The local browser delivery milestone is verified. All three fresh Hello,
Calculator and Notes conversations completed model `submit_run`, initial and
feedback previews on one Run branch, browser acceptance/release, and matching
reviewed tree, Release merge, deployed digest, runtime and Signals evidence.
The frozen `browser-local-v2-0628-final` receipts in
`local/acceptance/browser-local-v2-0628-final.json` and
`local/acceptance/browser-local-v2-0628-final-browser-suite.json` record
`end_to_end_verified=true`. The aggregate uses Foundry key
`signals-accept-001` and verifies cross-project bridge denial. These are private
installation evidence paths, not committed product data.

The `browser-local-v2-0628-faults` receipt remains `succeeded` and
`verified=true` in all four groups on the same current `a3bdabe` Delivery
digest. Both installations' 11 browser isolation checks and final loopback health probes
pass. Generic `local status` remains a liveness report with
`end_to_end_verified=false`; the authoritative browser receipts above record the
verified canary result. The six app
revision stages passed 77 unit tests and 394 real HTTP requests, including 210
disposable note-seeding writes; 394 is a request count, not a distinct-scenario
count. All six combined coverage qualifications exceed 80%. No manual app
build/checkpoint or direct API chat substitution was used.

Local native OAuth and API enrollment supply one-slot scoped execution for the
three apps. Stale access-only grants are withheld; no Foundry/host credential was
copied or provider/account limit bypassed. Operational observations are enabled.
The post-upgrade snapshot had Local 25 delivered events (16 Hello), Foundry 12,
and zero held items; these are snapshot counts, not current totals. Post-upgrade
controllers were healthy with zero active work or pending preview reservations.

Horde PR112's qualified 0.6.28 release repaired feedback review and automatically
recovered the old Hello Run. Its verified browser release freed the project
preview slot; a subsequent contradictory Run was cancelled without edits or
merge. Both histories are preserved separately from the three final cycles.
Foundry's original browser submission/feedback canary remains healthy without
Foundry acceptance or release.

The host acceptance restart-port repair passed RED/GREEN regressions, complete
System checks and independent review. It refreshes the private fixture port
after restart while preserving pinned artifacts, data and cleanup. This host
verification fix requires no product release or image-pin change. General
component publication/onboarding, production readiness and the conversational
`get_run` scope follow-up remain separate work.

### Concurrent component delivery

Foundry now has a separate native operator project, `foundry-components`
(`e547408b-0a4b-4d46-a9d6-9c62dcac6a32`), with two bounded delivery tasks:
Deliver registration `7f846d2f-18ee-4540-82ec-8ec466af48a8` and System catalog
`d1f5ab83-a554-4383-9b06-9341005b443d`. Their repository snapshots are Horde
`9bfac6bed3f36313a17e4f0eff324f9933cad933` and System
`84568665f9b78c412c485627d43bbd81707b9015`. Native Deliver administration
operations registered the project, separate Git repositories, runtime and
existing account grants; the authenticated setup API configured workspaces.
These bootstrap tasks are not browser acceptance Runs, have no preview policy,
and do not replace the original Signals canary.

The versioned planning template is pinned at
`48f47b801066df22657d603114b1b3b606f11883f8a9ecc221186eb478a69180`.
Each task first produces a source-grounded contract and receives a separate
review. Both planning and review stages passed with real Codex execution.
Matching submission retries returned the original two task IDs. Both workflows
now have revision 2 implementation and independent review stages, sharing the
reviewed registration contract
`b48e891c104a8cfa58164705bed077cc67659a95c96174165c82bb0aa661a59e`.
Deliver's registration implementation and independent native review passed.
Host repairs cover Mac fixture paths, setup-lock release on every ordinary
return, and release-fixture identity. Final qualification passed 991 tests
(three existing opt-in tests ignored), all 83 test suites, Clippy and the 18
offline installer tests. Changed Deliver modules have 86.67–97.30% line coverage.
[Horde PR111](https://github.com/gethamster/horde/pull/111) merged at
`31909098bb6c6505253bc30154fccd634631e76d`; final PR and main CI passed.
[Horde 0.6.26](https://github.com/gethamster/horde/releases/tag/v0.6.26) is
published from that merge; release workflow `36809803408` passed. The signed
manifest, trusted key, archive checksum, executable version, compiled protocol
1/schema range 2–11, exact-tag update check and public MCP version were verified.
Its qualified native base digest is
`sha256:12616f5d26b2f5b12ef2fecdaf266fdae816ae0c7c24687c061ee5f636768230`.
The preserved 0.6.26 System helper layer binds System merge
`8ba701482951d0de0fc139f8ecb1486a855a6d2f`, tree
`7838ac56fc053ec479c0b6ebd982ce983aecf89a`, and recipe
`d24557267efbcc4a4a16deba081aad29f8f0bb256a3ced886172bc4110214a2c`.
The actual Linux ARM64 image passed isolated native version, schema, worker and
admission-helper checks before either installation selected it.

System's catalog, strict registration client, packaged catalogs and schema
examples passed the full `./scripts/check.sh`. A typed response-body recovery
repair reconciles a truncated successful PUT through the original operation's
GET without another PUT. All 31 setup API tests pass; changed modules have
91.91–97.69% line coverage. The actual native System and Deliver binaries passed
an isolated authenticated registration, durable readback, exact replay after
restart, changed-content conflict and unauthorized-access test. This fixture
changed no live installation and does not replace browser acceptance.
[System PR63](https://github.com/gethamster/system/pull/63) merged as
`8ba701482951d0de0fc139f8ecb1486a855a6d2f`. The qualified native System CLI
is installed on the host; its compiled inputs match that merge. System has no
separate tagged binary release process.

System's native task retains a failed assembly attempt: integrating reviewed
main touched documentation outside that step's declared write scope. The runtime
correctly held the attempt. The qualified host candidate contains the reviewed
implementation and repairs; shipping it does not claim that native task completed.
No credentials were copied to workers. The new registration capability is now
installed in both qualified Delivery runtimes.

The shipped typed project-registration operation is in Deliver's private setup
API. System's catalog consumer follows that contract.
Registration alone cannot enable component publication: the current automatic
publisher admits only the legacy Foundry `system`/Signals mapping, and other
components require qualified recipes and explicit policies. Discover, Release
and Signals still lack general administration APIs; their startup configuration
must not be described as API-owned setup. One delivery owner controls integration,
version choice, publication and quiescent installation upgrades, with one qualified candidate
per affected component and reuse of its exact image digest.

Foundry's storage guard paused admission under disk pressure. Scoped Cargo
cleanup in this thread's Horde build directory and pruning two exact inactive
build-cache mounts restored healthy storage. Source, published images,
authoritative volumes and recovery evidence were retained. Only the enrolled
`foundry-codex-secondary` subscription, with controller-owned refresh
credentials, has verified current model execution. The original
`foundry-codex-subscription` account's access-only credential produced
`credential_refresh_required`; its grants are withheld from the new operator
project and the original Foundry System project pending owner renewal. The
existing secondary account and its one-slot limit are unchanged; no account
capacity or quota was increased. Both tasks retain failed/interrupted
attempts and their original IDs; the System assembly hold remains unresolved.
Two configured runtime slots do
not yet prove two usable subscriptions. Native task diagnostics provide this
new project's evidence; its Signals export and Discover browser grants remain
separate onboarding gates. Local remains one slot. Its authenticated model
execution and operational observations now work. The current installed-image
fault suite and all three final browser cycles passed.

The initial browser delivery implementation is published. Live Foundry use
identified usability and creation-response corrections that merged in Adam
PR209 and now run in Foundry. The completion gate
is three fresh browser-created conversations with model `submit_run` evidence,
initial and feedback previews, explicit browser acceptance and release, and
the bounded disposable fault suite. Previous app releases and direct API
submissions do not satisfy this new gate. The browser controls and automatic
preview pipeline have passed the Foundry initial and feedback preview canary;
the current fault suite validates registry reservations and browser mutation
reconciliation. The `browser-local-v2` observer attached to each final Local
conversation and verified acceptance, release and Signals correlation.

### Current browser and failure evidence

The human signed into the repaired Foundry UI. Browser retry reconciled the
original creation mutation, restoring session
`wrun_01M3RQW9T4CV8QJ9NWRSRAEQAC`, Run
`f4ffa6a3-8351-467a-a170-7c7576cf12fc`, and the same Thread/Brief association.
The conversation displays the completed model `submit_run`; no replacement Run
or direct API submission was used. Its initial automatic preview for commit
`cf1536cc9d066a3b7241ce1e2550d286df608986` passed HTTP 200, JSON and
`Cache-Control: no-store` assertions.

Browser feedback requested `Pragma: no-cache`. The same Run branch produced
revised commit `f3ec32c205bf756a5a265e340a1f8ad7dfdcddf8`, reviewed tree
`0c8a6c241f8d1905855d5ab1cf5d19a219047c6f`, and digest
`sha256:3f35320f6778de25ec7a4fab8ca508a87f9889989fde6b9c97be5cd082bf8fd1`.
Delivery automatically reviewed, validated, published and signed the checkpoint;
Release prepared the preview. The expired primary account first held review;
withholding its grant and resuming the same Run preserved that failure history.
Review then succeeded on the existing refresh-capable secondary account. The
revised preview returns HTTP 200, `application/json`, `Cache-Control: no-store`
and `Pragma: no-cache`, preserving the health fields. No manual build or
checkpoint command, Foundry acceptance, or Foundry release occurred.

Local's setup API has applied explicit project-owned preview policies for
Hello, Calculator and Notes, with pinned builder/runtime images, native
publisher, locked validation and private registry admission. All existing
released app data was retained. The earlier 0.6.26 Local receipt
`browser-local-v2-0626-faults`, owner
`system-fault-281eeec0d12e8a10c36693a2df5203e5`, records `succeeded` and
`verified=true` for all four disposable fault groups: interrupted worker and
reservation recovery; lost responses, stale heads and failed-health recovery;
admission contention, expiry, restart and existing-digest reuse under pressure;
and browser authorization, stale controls and uncertain-mutation reload.
Fixture runtime identities match the selected product pins. These fixture
operations use no model provider and do not prove any fresh application cycle.
Independent live browser isolation probes also pass all 11 checks in both
Foundry and Local, using separate probe sessions from the human browser.

The first fresh Hello Run was accepted and released by the user before its
required feedback revision, so it is retained as history rather than a passing
cycle. A replacement browser conversation confirms model `submit_run` for Run
`82e9f1d0-acd7-4c9d-b8cb-97ddd72a4d4b`, session
`wrun_01M3TV9V64ARX5HFVDKQM3QHZH`, observer key
`browser-local-v2-0626-rerun`. Its initial commit `95c70439` passed preview
assertions for a GET name-entry form and preserved decoded, escaped and default
greetings. Browser feedback implementation `0fca1c905` added trimming and
blank/over-64-character rejection correctly. Review then reverted that behavior
against the original criteria in `054cc984c3f715361c6c1fa33cb06214d7a95c71`.
The observer rejected the revised preview because the greeting did not trim the
supplied name. No acceptance or release of this incorrect revision occurred.
The same Run, branch, feedback and failed assertion remain the recovery target.

[Horde PR112](https://github.com/gethamster/horde/pull/112) merged as
`420f073bfaed7b66a927796717acc506930fcb72` for version 0.6.28. It supplies
trusted, project-scoped ordered feedback to review, binds publication freshness
to the feedback fingerprint, and reconciles legacy automatic reviews. Six new
regressions and all 42 preview tests pass. All local test targets passed across
segmented runs; formatting, Clippy and 18 offline installer tests pass. Feedback
coverage is 97.37% line/90.52% region, review is 93.55%/85.15%, and prompt region
coverage is 82.14%. A disk fixture now uses explicit 1/2/3 MiB hysteresis limits;
production thresholds and assertions are preserved. Final PR/main CI and all
[0.6.28 release](https://github.com/gethamster/horde/releases/tag/v0.6.28) jobs
passed. All 11 assets, pinned-key signature, Mac and Linux ARM binaries, compiled
protocol 1/schema range 2–11, public manifest and MCP version were verified.
The qualified image is
`localhost:17350/system/deliver-feedback-tools-0628@sha256:a3bdabe42db9c21e63f1c14ddc854177b9d0b8bae9a12405dcd8aec88792dc23`,
binding product commit `420f073bfaed7b66a927796717acc506930fcb72`, tree
`2986ed79e24c0290108d6693984f82754e3cb11b`, and recipe
`3bf64544249d945d12857650c4c4589a3bdd2036bef5a3165e8744a3266c5862`.
Its packaged native binary exactly matches the signed release binary. Carrier
packaging commit `fbf0c170070f331e2e8e48cc553dbe93d3a3919d` is separate
from the product source identity; runtime tools and configuration are preserved.
Foundry's quiescent 0.6.28 upgrade completed with a stopped schema-11 backup,
passing integrity, zero active/uncertain attempts and account allocations, and
healthy endpoints. It resumed with zero active work and pending preview
reservations. Automatic fresh feedback review `review.preview-6caa1bad`
succeeded in one attempt, preserving the correct `f3ec32` commit, `0c8a6`
tree and `3f353` digest. The original JSON health response and
`Cache-Control: no-store` assertion pass, as do all 11 live browser isolation
checks. No Foundry acceptance or release occurred.

The disposable `browser-local-v2-0628-faults` suite passed all four groups on
the qualified pins: interrupted workers, release failures, admission pressure
and browser authorization. Receipt owner
`system-fault-50e3fe1f304a3cc08ab9e9dca4e4b0d4` records the new run in
`feedback-review-repair/fault-state-0.6.28/acceptance/faults` within private
recovery evidence. Local's quiescent upgrade to the same digest completed with
a retained consistent schema-11 backup, healthy endpoints, one-slot capacity,
and drain disabled. All 11 Local browser isolation checks pass.

The original Hello Run `82e9f1d0` automatically recovered on its existing
branch to commit `b8bd9a9`, tree `b37472` and digest `cd6586`. Native
feedback feature assertions and all 12 tests pass; handler coverage is 95.74%
line and 92.19% region. This remains recovery evidence rather than a fresh
0.6.28 cycle because its original observer journal records 0.6.26 pins.
The recovered Run retained Hello's single project preview slot and prevented
the new Run from preparing its initial preview. After verifying the recovery,
browser acceptance and release of `b8bd9a9` succeeded; the original receipt's
release observer passed. An uncertain browser response reconciled to Released
after reload under the same mutation key. The reviewed `b37472` tree and
`cd6586` artifact were preserved, advancing main to
`fce043400d3a620e66c68ae3f3e6eb1f42cdff2f`.

A fresh 0.6.28 browser conversation confirms completed model `submit_run`
for Hello Run `3be47f10-5a98-4606-88c2-82be1fdfd62a`, session
`wrun_01M3TZEDKKJG1FP8ZW6MEKJB84`. The `browser-local-v2-0628` observer
attach stage passed. Its initial automatic pipeline produced commit
`af42d0`, tree `d17f10` and digest `3e337`, but Release rejected preview
preparation while the recovered Run retained Hello's project slot. This is not
a passing initial preview. Releasing the recovered Run advanced main; the fresh
Run then correctly held at `main_merge_conflict`, with its original pending
review still at zero attempts. Native `add_steps` and resume dispatched one
bounded managed-agent repair, `repair.main-fce04340`, with a 300-second budget.
The same Run, branch and history are retained; quotas are unchanged, and no
manual source edit, app build or checkpoint replaced the repair. The managed
repair rejected contradictory strict-main and permissive-original requirements;
no edits or merge occurred. Run `3be47f10` was abandoned as
`cancelled_after_product_requirement_conflict`, retaining its failure history.
The earlier 0.6.26 fault receipt proves only its recorded pins.

The final frozen key `browser-local-v2-0628-final` attaches a new Hello Run
`84cb6db3-0bcc-4207-adbb-2e104d022cec` to browser session
`wrun_01M3V0X4YBH54ETMPMTEYXD32R`; actual model `submit_run` and observer
attach are verified. Strict name validation is already present in released main,
so this fresh initial change adds a prefilled/resettable form while preserving
that validation. Initial commit
`195025568fe56a28f8e7e4ac96b890256a4b09f3`, tree
`8f86ed957f917236db21ce473702524a8b896c53` and digest
`sha256:dfb63158d4aa4924618e145cbc962e0ce1996b8ff5ef4877c0e45334d06c14f9`
passed the native initial-preview observer. Browser assertions also verify
trimmed `Alex & Sam` prefill and a working reset link. Feedback requesting a
usable escaped HTTP-400 HTML form was sent through the browser; reload
reconciliation completed. Revised commit
`61a18a113735a2bf92b30f3fc0e2487888852f56`, reviewed tree
`1cb44ce1393edf7d86df8f3196ccb532daf0dc25` and digest
`sha256:088584a6a15477dc516a3245b8309958ecc8c05ac4324be10c4a43d536b824b9`
passed feedback assertions on the same Run. Browser checks verify a usable
blank-name HTTP-400 form and an over-64-character markup input retained as
escaped text, with zero script elements. Browser acceptance and release
completed; the native release observer matches merge
`a0a6959fe679f23e7b8ef4e5535e36d92244b866`, reviewed tree, artifact/runtime
identity and Signals correlation.

The first release-observer call preceded browser mutation completion and recorded
`release_failed` because a matching completed operation was not yet available.
After the UI reconciled to Released under its original persisted key, the same
observer passed. That history is retained; no replacement release was created.
Initial 14-test coverage is 95.83% line/92.31% region for the changed handler;
revised 16-test coverage is 95.92%/92.54%, with changed production coverage 100%.
Earlier unit-only library line coverage was 75.45% initially and 77.44% after
feedback. Initial combined qualification passed 14 unit tests and 21 real HTTP
cases, measuring 96.97% library lines, 95.69% regions and 96.10% full-crate
lines. Combined qualification on unchanged revision `61a18a1` subsequently
passed 16 unit tests and 21 real-socket cases, measuring 349/359 library lines
(97.21%), 796/828 regions (96.14%), and 349/362 full-crate lines (96.41%). The
actual coverage gate now passes. Socket cases cover serving health and identity,
greeting/HTML validation, Unicode, 404s, request framing, malformed input,
transfer encoding, duplicate/invalid lengths, oversized/truncated input and
non-UTF-8 bytes. A private instrumented runner supplies normal LLVM flushing and
is excluded from the production denominator. This qualification made no
production edits, artifact publication or app checkpoint commands.

Calculator's next browser conversation confirms model `submit_run` for Run
`53aee94b-8f6a-4e27-bd5c-c7169dd30ad3`, session
`wrun_01M3V1NCKD5S0P200CE9DSZ4TF`. Attach under the same final key passed
after an initial read-side association lag caused one observer mismatch.
Calculator's initial preview passed on commit
`9866d834715b618cc5525f8f91a171db02b3863d`, reviewed tree
`35e121423fcf692396a64e1afe9a17c9112c00c1` and digest
`sha256:6d8a442cf2611681eb92a40737033ebd9d7408106c701e05a39b903a40d00216`.
Its combined qualification passed 11 unit tests and 33 real HTTP cases, measuring
96.88% library lines, 95.45% regions and 95.98% full-crate lines. Recorded failing regressions cover the initial change and its review repair.
Browser checks verify labelled operands and add/subtract/multiply controls.
The in-app browser blocked the plain-text calculation response with
`BLOCKED_BY_CLIENT` during both form navigation and a direct response visit;
no browser-rendered arithmetic result is claimed. Native HTTP arithmetic
assertions passed. Division feedback was sent through the browser, and the
native feedback observer passed on the same Run. Revised commit
`c099b50d8e406caa5ad71592a20bc2da5536adc2`, reviewed tree
`e4351dbb79788055e9344b1f2679fd7c57037fcd` and digest
`sha256:399f2418e2935ea0d68226084dc4a3ecbe81eae06794140c6680396edad860bf`
passed division assertions, including positive/negative zero divisors and
non-finite results. Browser checks verify the Divide option. Browser acceptance
and release completed; uncertain responses automatically reconciled under their
original keys to Released. The native release observer matches merge
`be372ed4476c358496e044196d041a3fc1d515f0`, reviewed tree, runtime artifact
identity and Signals correlation.

Revised combined qualification passed 13 units and 39 real HTTP cases,
measuring 97.16% library lines, 95.86% regions and 96.34% full-crate lines.
The 76.99% unit-only figure is retained as a historical partial measurement.
The follow-up summary says tests were added first but does not record an explicit
failure. A separate private RED replay ran the division, zero-divisor and
overflow regressions against the initial production revision; all three failed
with test exit 101. This proves regression sensitivity, without claiming that
failure was observed during the original implementation chronology.

Notes' fresh browser conversation confirms model `submit_run` for Run
`460bc2eb-4b2e-4a27-8008-a453b5d7b88d`, session
`wrun_01M3V2KZ3SJMQ2V7JQDB98A25S`. Attach under the same final key passed;
its automatic initial preview is healthy at commit
`db29d0571d18dd53b71f3cad8dda6154c135a06d`, reviewed tree
`ca49a072c57b30fdfc93fb52dc242e537d5a0069` and digest
`sha256:f9521702cb59f1b863a53ef40c53bcacaa9064dac9b71b5e788da9075c4f009d`.
Browser checks verify the search form and safe literal `q` handling. Combined
qualification passed 11 units and 138 real HTTP requests, measuring 96.49%
library lines, 95.79% regions and 95.81% full-crate lines. The RED summary
explicitly records five failures before implementation.

The initial observer first required the already-published artifact in the host
cache; pulling that exact digest did not build or republish it. A retry then
exposed a host fixture defect: Docker's randomized host port changed from 32903
to 32904 after restart, but the fixture retained the old origin and reported
connection refusal. Reading the current origin returned healthy HTTP 200 and
confirmed note persistence. The dedicated diagnostic fixture was cleaned up;
private `notes-fixture-diagnosis-974ded04-b829-4636-8d66-503ce9e7724e.json`
retains the evidence. The initial observer was held at that checkpoint; the
same Run is preserved. An expired human browser
session was reauthenticated with the existing Local installation credential,
restoring the original conversation without creating a new Run.

The TDD repair of host acceptance's restart-port handling now passes. Using the
candidate native System CLI with unchanged frozen product pins, the Notes initial
observer verifies the exact published `f952` artifact, 105-note seeding,
case-sensitive matching, search before the display limit, SQL-literal handling,
escaped content, total count and persistence after restart. Original failed
attempts remain; the receipt appended the verified initial stage without changing
initial/revised identities. ASCII case-insensitive feedback was sent through the
browser on Run `460bc`; uncertain responses reconciled under the same
persisted key. Revised commit `6a6ce05f23d7c56785a1139e5e16d2c27d8b84c3`,
reviewed tree `d92d66bc48046eb48fb1ac157da1916f88006779` and digest
`sha256:3b23aed583ae97bc160fb58fde96c3ac93d029622686cf65942862ac2b8749ec`
passed the revised preview and browser acceptance/release. Native verification
matches merge `d852290c1ae143526b9f5e7801e294a26b3d966d`, reviewed tree,
runtime artifact and Signals; the existing Notes snapshot remained one note.
The final browser query `q=ACCEPTANCE` matches the retained lowercase note,
shows total one, and contains zero unexpected `b` elements. Revised source
qualification passed 12 units and 142 HTTP requests, measuring 96.64% library
lines, 95.96% regions and 96.00% full-crate lines. The follow-up RED summary
explicitly records four failing tests before implementation.

The complete `./scripts/check.sh` passed after the code repair, recorded in
`system-0628-fixture-final-check.log` within private recovery evidence.
Independent correctness/security review found no high or critical findings;
cleanup ownership, private ports, invalid mappings and test realism were
verified. Fixture coverage is 23/23 changed lines (100%), including all 21
origin-helper lines; the full file measures 92.59% lines and 85.60% regions.
Four feature tests and 15 browser-component tests pass after verified RED/GREEN
regressions. No new product release or installation pin is required. All three
final cycles and the aggregate observer pass, including current runtime pins,
source/tree/main/deployment identity, Signals and cross-project bridge denial.

The earlier integrated System `./scripts/check.sh` passed, recorded in
`integrated-evidence-check.log` within private recovery evidence. The complete
check was repeated and passed after the host fixture repair,
as recorded above; Notes and aggregate qualification are now complete.

A read-only audit also found that chat `get_run` derives scope from
model-supplied input, whereas `submit_run` uses verified session scope. This
can prevent the conversational status tool from finding the submitted Run.
The scope usability follow-up remains open; no repair or release is claimed.

Scoped cleanup of root-owned compiled targets raised host free space from about
11 to 61 GiB, preserving production data and recovery evidence. OrbStack's
sparse disk has a roughly 2 TB logical capacity but about 275 GiB physically
allocated; logical capacity is not actual Docker disk consumption. A later
host snapshot reports 878 GiB free and 52% used; the additional gain is not
attributed to the earlier scoped cleanup.

### Earlier qualification and recovery

The following records preserve the delivery sequence. The current versions,
completed gates and remaining browser recovery work are stated above.

A host restart cleared the temporary component worktrees. Their source edits
were recovered into persistent worktrees, and validation passed again.
Installation state and existing application data survived. The four private
Docker engines initially held stale PID files; restoring the pinned image's
standard Docker entrypoint cleanup recovered them without replacing data
volumes. Both controllers resumed with zero active workers, retaining Local's
one slot and Foundry's two. All three released Local apps passed health probes
after recovery. This recovery does not satisfy the fresh browser milestone.

Recovered source validation passed `./scripts/check.sh`: 362 Rust tests across
the example apps, library, binaries, and integrations; strict Clippy; SDK race
tests and vet; three Helm charts; and OpenTofu validation. Real TCP regressions
cover delayed admission headers and Mac accepted-socket behavior. The latter
also passed 50 isolated repetitions and the library suite with 32 test threads.
Independent source review found no remaining high-severity issues. Horde's
automatic preview implementation is in [PR103](https://github.com/gethamster/horde/pull/103),
with 935 local tests and 92.57% line coverage across its new preview modules.
Horde PR103 merged; its 0.6.20 release workflow found a fixture privacy assertion
that mistook a valid cooldown timestamp for a card suffix. The deterministic
regression and reviewed fix merged in
[PR104](https://github.com/gethamster/horde/pull/104). The 0.6.21 release then
failed the Mac Intel drain regression's 500 ms response wait after validation
had started; its other release jobs passed. Test-only scheduling and wall-clock
regressions merged in [PR105](https://github.com/gethamster/horde/pull/105).
Concurrent load passed 24 responsive scenarios and 12 intentional
event-loop stalls rejected by the elapsed-time guard. Changed test-region line
coverage is 98.10%. CI also exposed an early polling cutoff in the
main-advancing-during-push fixture. An eight-second push-hook regression and
terminal-state observation corrected that fixture; 24 concurrent cases passed,
with 97.72% changed-region coverage. The final local Horde suite passed 940 tests
across 82 suites, with three existing opt-in scenarios ignored. All current-head
CI checks and the [0.6.22 release workflow](https://github.com/gethamster/horde/actions/runs/36681427332)
passed, including Linux ARM/AMD64 and Mac ARM/Intel checks, publication,
installation from the public release, and website release health.
[Horde 0.6.22](https://github.com/gethamster/horde/releases/tag/v0.6.22) is published;
the signed manifest, trusted release key, Mac ARM archive checksum, and native
executable version were independently verified.

Adam's browser flow is merged in
[PR208](https://github.com/gethamster/adam/pull/208). All nine PR and merged-main
CI checks passed, and [0.1.7](https://github.com/gethamster/adam/releases/tag/v0.1.7)
is published. The Mac ARM archive checksum and executable version were verified.
Foundry retains the source-bound Runs digest
`sha256:190037f9d24bed2a81dd29bfdd416ee56d589054985122cb1a9fc01b66000c7f`.

Adam [PR209](https://github.com/gethamster/adam/pull/209) adds the usable browser
layout and corrects validation of the real conversation-creation response.
It merged as `aef8819105ce404c20e7b032a59fc1697f056a0e`, preserving reviewed
tree `be76be1eb194c84def811dba5e94cba6712a6cd6`. All nine
[current-head checks](https://github.com/gethamster/adam/actions/runs/36733290349)
passed. Shard 4 first failed during an unchanged sandbox bootstrap and passed
one bounded retry without weakening the check. Workspace tests passed 11,552
tests with no failures and 21 existing ignores. Focused checks passed 30 native
tests and 43 production-WASM browser tests, including a native-host creation/reload
regression. Browser transport line coverage is 88.04%, and the native client
component has 91.84% coverage. Independent security review found no remaining
findings. [Adam 0.1.8](https://github.com/gethamster/adam/releases/tag/v0.1.8)
is published from that merge. All six release jobs passed, covering the four
platform builds and publication of nine assets. The Mac ARM archive checksum,
combined checksum entry, and native executable version were independently
verified.
The final native Discover image binds that merge and reviewed tree to digest
`sha256:a304330ba24b0149d3c43b24a709e18eb33d5ec3e78223156d9d40b92e4cabf1`.
After a quiescent native upgrade, all eight health endpoints passed. Only the
Discover pin changed; configuration hashes and the other image pins were
unchanged. Runs rejoined Discover's recreated network namespace, and Delivery
resumed with two slots and zero active work. At that checkpoint the browser
was signed out, receipt recovery awaited sign-in, and the installation-token
form still had an incorrect Google label. The later 0.1.10 installation and
browser canary above resolved those gates.
Adam [PR212](https://github.com/gethamster/adam/pull/212) merged that label repair
as `c65dc4777d56a1d0d8590e851b2063575aa48e9e`, with the same tree as its
nine-check passing PR head.
After integrating the structural fixes in PR211, 49 native and 53 browser tests,
formatting, and Clippy passed. The official
[0.1.10 release](https://github.com/gethamster/adam/releases/tag/v0.1.10) and all
six release jobs passed; archive checksums and executable versions were verified.
System qualified the Linux ARM64 Discover image
`localhost:17350/system/discover-browser-0110@sha256:ca2c315813cd8c93fafd70b32ea2975c1c9d2e50ea01f04973827a7e41876091`
against source `c65dc4777d56a1d0d8590e851b2063575aa48e9e` and tree
`2db095d293b35d8679a202514b7d726104aac9fc`; isolated execution reports
`adam 0.1.10 (adam-build 0.1.10)`. A separate AMD64 cloud publication is also
qualified. This repair is now installed in Foundry and Local; Runs stays 0.1.7.

The earlier 0.1.7 Foundry upgrade was drained with zero active work.
All eight exposed loopback health endpoints passed afterward. Delivery's setup
API applied the project-owned preview policy successfully, and the controller
resumed with two slots and zero active work. The private admission service
responded from Delivery, mounted the registry read-only, and had neither a host
port nor a Docker socket.

Before the 0.1.8 repair, browser sign-in passed and a real Foundry chat requested the
Signals GET `/healthz` change to add `Cache-Control: no-store`. Server-side
submission created Run `f4ffa6a3-8351-467a-a170-7c7576cf12fc` on its durable
branch. At that stage its browser creation operation was unconfirmed because
the response validator rejected the successful receipt. PR209 corrected the
contract, and the later browser retry above confirmed the original receipt.
The planner attempt then failed with
`access token renewal requires the controller refresh owner`. Its selected
primary account has an access-only credential, which cannot renew itself.
The latest owner login export matches the existing secondary provider
identity, so it was not installed for the primary account. That audit changed
neither credential; optional primary maintenance awaits clarification.
The retained secondary owner credential was previously imported
through the normal account credential API into the same existing account as
credential version 2 with controller-owned refresh capability. Account IDs,
grants, provider configuration, concurrency, and quota limits remain unchanged.
Account reservations returned to zero after the failed attempt. Read-only
inspection then confirmed that the Run's roles have no account pin; each new
attempt selects from the existing pool. A normal resume preserved the same Run,
branch, and failed attempt history. Planning, implementation, and review each
succeeded on the second attempt through the unchanged pool. Primary renewal
was not a prerequisite for this recovery.

The original conversation's recorded model stream confirms a completed
`submit_run` tool call with the original mutation key and that exact Run,
Thread, Brief, and branch. Its session is
`wrun_01M3RQW9T4CV8QJ9NWRSRAEQAC`. A normal authorized conversation-snapshot
read reconciled the stored submission after the branch became available;
it reused the recorded Run without submitting another task. This verifies
server-side association recovery; browser confirmation followed as recorded above.

The automatic pipeline completed review, validation, native publication,
signed checkpoint creation, and guarded branch publication for agent commit
`cf1536cc9d066a3b7241ce1e2550d286df608986`, reviewed tree
`9c7bc757f5cdb853b077a76ed025f42f60961ecb`, and recipe
`7c4e614b0004b9a3e42fc9291297c7288aff8df1a76a00431dd9d65a4957c163`.
The fresh preview uses digest
`sha256:196e94f48bcfb9921eabe9f537b06d5099ef7d412bcce1ea989412b013346224`.
Independent inspection matched the publisher receipt, checkpoint, preview
record, and running container's source, tree, recipe, and image identity.
GET `/healthz` returned HTTP 200, `application/json`, `Cache-Control: no-store`,
and the preserved `status`, `service`, and `contract` values. No manual app
build or checkpoint command was used. This initial preview was subsequently
superseded by the browser feedback revision recorded above. The same Run remains
open; no Foundry acceptance or release has occurred.

Before the observations upgrade, a read-only audit found 30 observations in
Foundry Signals, all acceptance history, with none for this Run at that time.
Runs' publisher forwards verified release observations, and the new Delivery
exporter now correlates historical worker failures as verified below. Other
failure classes and scoped agent investigation remain gates. The build and
deployment runtimes are present, but automatic Foundry publication currently
permits only the Signals component. Complete control-plane self-update and
recovery remain separate gates.

The operational gap is now being closed through reviewed component changes.
Signals [PR10](https://github.com/gethamster/signals/pull/10) and
[PR11](https://github.com/gethamster/signals/pull/11) merged trusted, opt-in incident
detection and pinned packaging. Its 0.1.5 native Foundry artifact was published
from merge `746992c822b6f252ae51866de89ad66f0e6eb709` with ARM64 digest
`sha256:df1ace8418bbb1d09f4cccdd1f98f3122a7aee195d9a5326e39a4a2a14103c3f`;
the same source was published to GAR for AMD64 with digest
`sha256:8580f11742564d8625667aec7ac9f0e17adf89c08f7db9d7a43ade17550438e0`.
Isolated incident fixtures passed on both actual published images, and all
owned containers, networks, volumes, pods, Secrets, port-forwards, and private
fixture credentials were removed. The ARM64 fixture proved acknowledgment
replay and ClickHouse recovery; the AMD64 fixture omitted ClickHouse and
verified outage handling and retained incident identity after restart.
Neither fixture ingested the original live Foundry Run.

Horde [PR106](https://github.com/gethamster/horde/pull/106) adds durable structural
failure capture, a separate credential-bearing exporter, and bounded
project-scoped diagnostics. It merged as
`9d1c51152ae032345e1cabe9c383b2ebb14c98fd` after all 12 current-head CI checks,
Website checks, and CodeQL passed. Tag `v0.6.23` points to that exact merge;
the [release workflow](https://github.com/gethamster/horde/actions/runs/36763994440)
passed all 17 jobs and published 11 assets. The release signature, trusted key,
Mac ARM archive checksum and binary version, and public website and MCP version
were verified. The signed manifest declares `schema_max=10`, while the binary
uses Store schema 11, so 0.6.23 is not qualified for installation. Published tags
and artifacts remain immutable. Horde
[PR108](https://github.com/gethamster/horde/pull/108) merged as `d4b9c20`, and
tag `v0.6.24` was published with
[release workflow 36773001834](https://github.com/gethamster/horde/actions/runs/36773001834).
The 0.6.24 release published 11 assets. Its trusted key, signature, Mac ARM
archive checksum, and binary version were verified, but its signed manifest
still declares `schema_max=10` while the tagged source uses Store schema 11.
0.6.24 is also not qualified for installation despite all 17 release jobs
passing. [PR109](https://github.com/gethamster/horde/pull/109) merged as
`9bfac6bed3f36313a17e4f0eff324f9933cad933`. Local checks passed 976 Rust tests
across 84 suites, 18 installer tests, 241
website tests, formatting, Clippy, and check/build validation. Audit found no
vulnerabilities, and independent security review was clear. Release-script
coverage is 92.59%. [Horde 0.6.25](https://github.com/gethamster/horde/releases/tag/v0.6.25)
is published from that exact merge; all 17 jobs in
[release workflow 36776828634](https://github.com/gethamster/horde/actions/runs/36776828634)
passed. The trusted key, signature, Mac ARM archive checksum and binary version,
compiled schema range 2–11, metadata checks without creating state, exact-tag
signed update check, public manifest, and public MCP version were verified.
0.6.25 qualified for upgrade and was installed in Foundry before 0.6.26.
The PR106 local suite passed 967 tests across 83 suites, with zero failures and three existing
ignores. The new drain code has 82.92–95.32% line coverage.
Source fixes freeze admission requests before POST dispatch and hold drain
until uncertain reservations are reconciled. Foundry's original legacy
reservation has now been reconciled through the normal status path; the full
disposable drain-fault suite remains separate evidence.

System [PR56](https://github.com/gethamster/system/pull/56) and
[PR57](https://github.com/gethamster/system/pull/57) merged as `c2d900e` and
`c025558`, packaging the isolated exporter and explicit Delivery setup
operation. [PR58](https://github.com/gethamster/system/pull/58) merged the final
helpers as `f50eec3`; the native System CLI from that source is published to the
host. System's full check passed, and independent security review was clear.
The current publisher source validates automatic image inputs before a fresh
pre-admission probe returns and before publication, and rebuilds cached artifacts
that were never published.
Publisher line coverage is 84.77%, and recipe validation is 99.31%. The native
ARM64 0.6.25 Delivery overlay and bridge were published and installed in Foundry.
The overlay digest is
`sha256:30ad5ac05e806dd8adef51e1cc188e9a0e83b33d7ef43c4208acdc5c3eabb4e5`,
and the bridge digest is
`sha256:27a93c9ce3e67cd0b9bd82b4bcf9dbc97f5bc659e64777d62936d98058d1d03c`.
The actual published overlay and Signals image passed all 11 isolated transport
checks, including exact source and native schema compatibility, lost successful
acknowledgment replay (202 to 200), exporter and Signals restarts,
409 holds until explicit API retry, one finding per synthetic identity, exact
source association, and exporter-only token isolation. Its outbox was explicitly
SQL-seeded; no daemon or model worker ran, and it does not establish live
controller failure capture. All owned containers, volumes, networks, and fixture
token files were removed.

Before the 0.6.25 installation, Foundry was drained and its writers stopped for
a fresh consistent private schema-10 backup. Integrity passed with zero running
or uncertain attempts, allocations,
active publications, and pointer reservations; one legacy admission intent was
retained. Signals WAL and SHM files were preserved, and the before-migration and
post-migration backups remain private. The installed runtime migrated to schema
11 with passing integrity and zero running or uncertain attempts, unresolved
account allocations, active publications, or pending preview reservations.
The original legacy reservation's exact identity and released state were first
verified by a read-only GET, which changed no Horde database state; normal
controller reconciliation then recorded it as released.

Runtime inspection matched the qualified Delivery, Signals, and bridge images.
Only the exporter has the read-only telemetry mount; it has no exposed ports or
Docker socket, and the controller and setup service have no telemetry mount.
The explicit setup API enabled project-scoped capture from cursor zero. Ten
real historical failure events were delivered with zero pending or held items.
The original Run's event 340 has one delivered outbox entry and one finding with
its exact Run, Thread, Brief, and project association. Its normalized reason is
`attempt_failed`; the observation does not identify the historical authentication
root cause, and credential diagnostics remain separate evidence. A controlled
exporter/Signals restart preserved the same
finding and observation IDs, and repeating setup produced no extra effect.
Account identities, grants, reservations, usage, and reset values were
preserved; only the normal provider observation timestamp refreshed.

Horde 0.6.25 resumed with zero active work, two slots, drain disabled, and zero
pending preview reservations. All eight health endpoints passed, and the
original preview retained its JSON response and `Cache-Control: no-store`.
All other image pins were preserved; Local was untouched at that checkpoint.
Google Cloud CLI authentication worked. Automated service probes,
dead-controller detection, capacity queue visibility, and safe control-plane
recovery remain open. Later browser sign-in, receipt recovery and feedback
passed as recorded above; all three final Local browser cycles subsequently
passed under the frozen final key.

The disposable rehearsal passed all four fault groups: interrupted workers and
account release; Release replay, stale heads and health recovery; admission
pressure with deployment of an existing digest; and browser authorization and
uncertain-response reconciliation. Its private version-two receipt records
`verified=true`. Browser fixture mismatches in the public head field, simulated
Git allocation, and artifact/main identity were corrected within the isolated
fixtures. Reservations were released and owned containers cleaned up. This
rehearsal used candidate pins. The fresh current-source rehearsal also verified
the authenticated Release preview's Run, commit, and digest. Instrumented line
coverage is 93.70% across the fault modules and 93.58% in the changed browser
fixture file. System's final check passed 365 Rust tests and all required SDK,
template, and infrastructure checks; independent fixture review was clear.

The definitive `browser-local-v2-faults-001` suite then passed on the earlier
0.6.22 overlay and published Adam source pins. Its fresh receipt
`system-fault-1c5af6a5b094be980747d91eb70a1a0c` records `succeeded` and
`verified=true` for all four fault groups. Nine owned container identities
matched the exact pinned images. Account reservations returned to zero, and
all owned containers and networks were removed. Fresh instrumented coverage
is 92.57% across the fault modules and 92.66% in the changed browser fixture
file; 257 library and six fault integration tests also passed. The native
artifacts bind Horde merge `e59712c9c0bcfe9e0599588d3e6ae5658843cdad` and System
merge `b248a0313ee8c31e383d525e6986cddef82d4df0` to the reviewed source trees.
This verified the isolated fault gate for those earlier pins. The current
0.6.26/0.1.10 suite has since passed as recorded above. Neither fixture suite
establishes a real browser delivery cycle or any of the three fresh application
cycles. Foundry browser recovery and feedback subsequently passed, followed by
the qualified Local upgrade.

Final production line coverage is 92.79% for admission, 89.85% for the publisher
and source handling, 95.54% for initialization, 99.08% for rendering, 82.80% for
runtime operations, and 98.13% for local setup. Shared acceptance is 84.59%; the
new browser observer is 93.34%. The definitive fault harness coverage is
recorded separately above.

| Earlier work | Owner | Historical checkpoint |
| --- | --- | --- |
| Scoped Compose installation and generated private configuration | compose_foundry | Installer and scoped configuration tested; registries and build/deploy daemons running for both installations |
| Branch integration, validated tree, Docker worker packaging | delivery_docker_branch | PR95–97 merged; 0.6.14 tag pushed and release workflow running. Explicit failed-step recovery is under test before PR98 and a new native image |
| Tree-equivalent merge promotion and Docker target | release_branch_compose | PR7 and PR8 merged; Release 0.1.3 native image deployed; 42 tests passed; live WALGIT atomic dual-ref and head-race proof passed |
| Local Discover identity and artifact display | discover_local_identity | PR203 merged after all nine checks passed; PR205 local browser isolation is running in both installations and passed 11 live cookie checks per scope; CI remains queued/running before merge |
| Three small Rust projects | rust_example_apps | All three independent WALGIT seeds and workspaces registered; real Hello agent edits and six tests observed. Guarded same-Run recovery driver is being tested; no accepted app artifact yet |
| Native bootstrap, artifact receipts, full acceptance | Root | Publisher source/tree/platform/recipe identity and registry push reconciliation verified; 182 System tests, bridge checks, Helm lint, OpenTofu and schemas pass. Full live product acceptance pending |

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
previews remain on `127.0.0.1`. Native images from the reviewed 0.1.6 source
tree run in both installations. A live CookieJar gate passed eleven checks in
each installation, including cross-host withholding, CSRF rejection, logout,
and replay denial of the old cookie. Bearer-token cross-installation and project
Git authorization denial probes also passed.

A disposable WALGIT repository exercised Release's real atomic smart HTTP code.
It advanced both references with a tree-equivalent merge, then rejected moved
Run and `main` heads without a partial `main` update and rejected a
non-fast-forward push. The fixture was removed. The separate signed-tree
mismatch gate has a unit test but has not been repeated live against WALGIT.
An OCI manifest and its blobs were also copied from Foundry's registry into
Local's registry with exactly the same digest. That copy did not deploy the image.

Docker execution is trusted within each installation. Projects have separate
grants and application volumes, but agents share the controller's workspace
filesystem. This is not an untrusted multi-tenant filesystem boundary.

Outstanding acceptance: committed agent iteration and feedback revisions;
signed previews and same-digest promotion; retry/health failures; cold/warm
application timings; Foundry
component promotion and the subsequent Local suite. Signals already records
observed stages and failures. No completion claim is made for the remaining gates.

Foundry's Discover agent submitted a real Signals Run on its own branch. Its
first bounded service and test edits, like Hello's edits, remain in a failed
agent worktree without a commit. The agents did not execute `git add` or
`git commit`; no current Git filesystem error appeared in their command output.
The checked local Codex execution policy can write the exact Git metadata path.
Deliver is adding an explicit, project-scoped recovery operation that will
validate a failed agent's claimed changes, run required checks, create a
provenance-bearing commit, integrate it into the same Run branch, and retain
the failed attempts in its audit history. No further model retries are being
issued while that operation is built and tested.

The recovery operation has passed eight focused Horde fixture tests, including
scope denial, failed validation, changed Run head, and retries after both the
worker commit and a two-parent Run merge. Both acceptance drivers now have
recovery stages and verify the resulting merged tree. No recovery operation has
been invoked against the live failed Runs yet. The native 0.6.14 release
workflow and Adam 0.1.6 CI are still running; their source trees are deployed
but publication must be verified before shipping those revisions.

At the initial pool audit Foundry had one authenticated Codex subscription,
one slot, and five executor account pins. Horde's scheduler already supports
multiple granted accounts, per-account limits, and durable reservations.
Foundry and Local have separate reservation ledgers, so they must not both
claim the same upstream account as independent capacity.

## 2026-09-27 live continuation

### Current handoff (latest update after account unpin)

Horde PR98 merged at `49dca781` with the tested recovery tree; its 0.6.15
release workflow is queued. A separate guarded account-unpin change is PR99,
rebased onto main at `2417533f62938377308a0189775e5997da04af9b`
with the same tested tree `d91c004e057b3220123968ed2cccd33fe82014f2`
as native image source `b360b02514d20d6ade7a3ccc76b2e98e21a5f41f`.
Both installations run exact Deliver digest
`sha256:9840b5283f801d7f4869bd26d5ac2bff462a3679fcb59deaef4e80700cf56e61`
and matching project-scoped bridge digest
`sha256:5f0bd167eeeef9e635aa2851a61bfa9207793c29113e9734282e46eec04076d0`.
No deployment build ran; image identities, bridge health and schema were
verified. The System bridge allowlist/test source is commit `b14575e`.

The existing Foundry Signals and Local Hello Runs were each unpinned through
their project's HTTP bridge with a private saved idempotency key. Replaying
the same request returned its receipt; read-only verification found the old
account absent from saved settings and exactly one audit event per Run. Run
status remained `running` immediately after unpin. Local Hello's pending
review dispatched and succeeded on a fresh attempt. Its original branch head
and tree remained `5f041db9…` and `cf947cf3…`. Its first explicit ARM64 image
build/test took 50.135 seconds and produced immutable digest
`sha256:a5ac9536498e0fd7f23f2e6822d207a3b8e452b08a2e90cf4ce2dc46cbc085bf`.
Foundry's pending review/planner followup also succeeded on the same Signals
Run. Its first artifact build took 8.541 seconds and produced digest
`sha256:3420afc8d4ad2205efd58455f0cb954ba0ba9acd5ce412196c0085bef570ada5`.
No new Run or branch was created. PR99 has since passed and merged; both first
healthy previews are verified, while full feedback and release acceptance
remains open.

Both first checkpoint calls returned bridge 502 before writing any checkpoint
event. The acceptance drivers sent `validation` as a nested array of command
argv; Horde's versioned protocol requires one flat string array. Both drivers
were corrected and tested; each saved key then replayed against its existing
image digest. Read-only audit now finds `run.checkpoint_verified` in both
Runs. Local Hello's checkpoint took 4.9 seconds, and its stable preview became
healthy 6.6 seconds later with the exact built commit/digest and no rebuild.
Foundry Signals preview is now READY at `http://127.0.0.1:17330` with health
200 and the exact signed commit/tree/digest above. A scoped Release
configuration restart moved disposable preview SQLite to writable `/tmp` and
omitted its unused root-owned volume; no image rebuild ran. Adam shows the
same exact preview identity. Both Foundry and Local now have first healthy
previews.

Hello feedback targeted one eligible idle implement worker and Horde natively
woke a new step on the same Run in 0.011 seconds. The agent changed `src/lib.rs`
and passed six tests, but three attempts could not create Git's `index.lock`
because Codex protects worktree metadata even though the parent path is in
its workspace-write allowlist. After the unrelated planner attempt settled,
Horde recovered that same dirty worker worktree, validated and committed its
agent-authored change, and integrated a changed Run tree in 5.1 seconds. Its
followup review succeeded after the Run branch advanced to `744540f8…`;
additional native followups are still pending, so the second build/preview is
pending. A separate
opt-in trusted in-container Codex sandbox setting is being implemented to
prevent this repeated three-attempt cost for later Runs. Default Horde
workspace sandbox behavior is unchanged.

Foundry feedback also delivered against its exact first preview commit and
woke an implementation step, but readback found three new native followups
including review and planner work. The driver held rather than accepting an
ambiguous revision. The targeted Adam Runs image and Horde events are being
checked for the source of these extra followups; no second feedback was sent.
Horde PR99 has since merged at `72e4ae73` with the tested tree and pushed the
0.6.16 tag; its release assets are still building. Adam PR206 CI is still
running. The full three-app/release acceptance remains open.

#### Bounded feedback wake continuation

Read-only message audit showed Adam sent exactly one targeted feedback message
to the intended implement worker. That worker broadcast actionable task mail;
idle planner/reviewer workers then broadcast more, causing recursive native
followups. Horde PR100 adds a send-time `wakeable` message bit (schema 9):
agent-generated followup task broadcasts remain in mailboxes but cannot wake
another followup. This preserves separate child-question notifications. The
first candidate was rejected during review because it interpreted historical
mail using the sender's mutable current step; the final reviewed source is
`8835a3b50233dc43aa74d17429b94ca391630a46`, tree
`3bc710f0b9bab2c631665a5d3215227cdc3cd4ae`.

Foundry and Local now run its native ARM64 Deliver digest
`sha256:58e4edf435210978a4961b52d3e9e934f9cd8580c115fe85fab08a59ad61975b`
with matching bridge digest
`sha256:3c951be1fa68ec4ba663ca0bbd5eeead1db71f2c451e2bc64e4f4a02d1a1c5ad`.
Both were installed with targeted `compose up --no-build`; exact image IDs,
bridge health, SQLite schema 9 and the `wakeable` column were verified. Both
installations were drained before replacement with zero active attempts.

Local Hello resumed on the same Run after its original feedback revision was
integrated at `744540f81d027235bac58b69d5e7948135499df7`. The old queued
steps finished under the corrected runtime; task status is `succeeded`, all
14 steps are terminal, and there are zero active attempts or unanswered
questions. No further recursive step appeared. Foundry is resumed and its
quiescence is being checked. Local built and tested the revised Hello head
`744540f81d027235bac58b69d5e7948135499df7` (tree
`e34abc2003444a7d4bdd2d83b78a7f4a277aab11`) in 2.867 seconds with its
warm cache. The immutable second image digest is
`sha256:72c6d33db45549c3257839298f088aeed4f72b471d896bf648778f54ba6dcedf`.
The existing stable preview was updated and verified against that exact commit
and digest in 26.8 seconds, without rebuilding. The first Release-driver call
returned HTTP 403 before a release receipt or `main` advance. The installer had
given the local operator only `operator`; Adam requires `approver` for acceptance
and `release` for promotion. System commit `249d497` corrected generated and
existing local grants in both scopes without changing other principals or
credentials. Only Discover and Runs were recreated with `--no-build`; their
health and locked images were verified. Full System checks passed with 209
Python tests, Go race/coverage/vet, Helm lint, OpenTofu validation, and 18
contract schemas.

The same Hello acceptance/promotion idempotency keys then succeeded. From
expected `main` `8fe7dfd6`, Release created merge commit
`de870a22668c973c52822ddf45e21de490020901`, distinct from the built
commit. A read-only WALGIT fetch verified that `main` points there and its tree
exactly matches the reviewed `e34abc2003444a7d4bdd2d83b78a7f4a277aab11`.
Local deployed the existing digest above, verified `/healthz` and `/identity`,
and returned the same identity on replay. The artifact promotion stage took
0.49 seconds and executed no build. PR100 current-head CI and its v0.6.17
release remain open.

Foundry's revised Run also quiesced: all 10 steps succeeded without another
recursive followup. Its existing branch head
`5a0df23f5c9a5b8b0fff9e526d1a9cfbc57643e7` (tree
`86b9ce940c49fab8668b8ffd7edcd36da7de7dbc`) built in 9.373 seconds with
warm caches and published the immutable digest
`sha256:67c66747b5cd1d170f6e0149bfdb6519c1569ee0670dd948519f7c9272dcf9d9`.
Checkpoint verification and publication succeeded. The stable Foundry preview
at `http://127.0.0.1:17330` reports health 200 and shows that exact commit and
digest. After the grant fix, Release accepted the frozen checkpoint from
expected `main` `a0c27cf`, created merge commit
`01af85b771971b4b6a027c809ae8d5f47132bb75` with the same reviewed tree,
and deployed the reviewed digest above. Production Signals health reports
`contract:foundry-v1`; replay returned the same release identity. Acceptance,
promotion, health, and replay took 0.688 seconds without a build. Foundry is
now applying the verified component association to Local. That component
promotion succeeded in 4.35 seconds using the existing digest. Local's pinned
Signals image and live labels match Foundry's original built commit and tree;
`http://127.0.0.1:17404/healthz` reports `status:ok`, `service:signals`, and
`contract:foundry-v1`. The receipt records
`component_promotion_verified=true` and `end_to_end_verified=false` because the
post-promotion three-app suite remains open. No build ran. The promoter's
whole-stack Compose update also recreated WALGIT at the same digest due config
drift; it recovered healthy, and a targeted-service promoter fix is pending.

The next gates are Calculator and Notes agent-driven revisions/releases and
the full post-promotion three-app acceptance suite.
Adam PR205 merged;
PR206 contains targeted feedback routing with the same source tree as the
deployed native image and is waiting for CI. Its v0.1.6 tag is not yet pushed.

After component promotion, System commit `bf71c66` narrowed the promoter to
the changed Compose service under the Local lease. Full checks passed with 210
Python tests. A live no-build Signals invocation took 0.6 seconds and left
Signals and WALGIT container IDs unchanged, with both health endpoints healthy.
System commit `45c4325` makes Calculator/Notes direct Run submission save a
fresh idempotency key before the first POST and reuse it after a lost response;
the full relevant Python suite passed 211 tests. Those projects were seeded,
but their Discover model attempt failed before Run creation because the
configured Anthropic account reported insufficient credit. Their real Codex
agent Runs are therefore submitted through Discover's idempotent HTTP API;
new chat-driven submission for these two remains unverified. Hello previously
proved chat-driven submission.

A private tool output exposed truncated Local Bridge development tokens during
project lookup. All three Local project tokens were immediately rotated in
private Runs/Bridge configuration, with only those two services recreated
without a build. Nine probes confirmed each replacement works only for its
own project; old and cross-project tokens return 401. Foundry credentials
were not changed. Calculator and Notes submissions resumed after rotation.
The first Calculator direct submission then exposed a separate cross-service
race: Horde accepted a task before allocating its integrated workspace/branch,
so an immediate summary returned `run.head_commit_sha=null`. Discover treated
that temporary state as a permanent mismatch (HTTP 409) and left its
`action_intent.run_id` null even though Horde had created the task. A second
fresh key repeated the outcome. The two existing Calculator task IDs are
`99572e33-a1e1-47b1-bd0a-d8ed9b29212a` and
`96a58858-8655-4204-8f93-4d6bdba3cc62`; neither has an Adam Run row yet.
Further Calculator/Notes submissions are held while Discover and Deliver
repair pending-head reconciliation and select one existing Calculator task.
No third key or task should be created to work around this.
Source inspection found Horde already returns a durable task ID and a
deterministic branch ref immediately; its head is allocated lazily when the
first workspace starts. Discover must bind that durable ID before requiring a
head and reconcile with the same Horde `request_id` after a lost response.
The Calculator task for the original key (`99572e33-...`) had no attempts,
workers, or branch head and was safely canceled. The matching `direct-v1`
task (`96a58858-...`) is canonical and remains pending. Notes already has
task `42704d07-...`, also preserved for reconciliation. No new task keys
should be sent for either project. A missed private acceptance-client token
file was also updated after rotation; all three project tokens now pass actual
scoped Bridge authentication, while old and cross-project credentials remain
denied.

The next scheduler hold was explained by submit-time executor pins to the
original Local account, whose provider usage was 94% above Horde's 90% switch
threshold. The second account was authenticated, granted to both projects,
observed at 0%, and had no reservations. Guarded, project-scoped
`run_unpin_account` removed all five pins on each preserved task; each replay
returned the same response and the audit contains one unpin event per task.
Notes' plan attempt succeeded and Calculator's plan attempt began afterward.
The submission default that pinned new Runs is still being corrected.

Adam's pending-head reconciliation fix is committed as `2869b1e` on a stacked
branch over targeted-feedback PR206. Its regression reproduced the old 409,
then passed with a 202 `initializing` response that binds the durable task ID
and branch ref. Same-key retry can finish the Adam Run once the head exists
without another Horde submission. The 48-test Runs suite, clippy, formatting,
and diff checks passed. A native `adam-runs` image and targeted digest-only
Local rollout are pending. Horde PR100 meanwhile merged at `25ba3f46` with the
tested tree and pushed v0.6.17; its release workflow is pending publication.

Adam's integrated PR207 checkpoint `a95c72e` (tree `5dbc945`) was published
as `adam-runs` digest
`sha256:cd626b2ac3f6bbac643a0a28922657c9d5e4d4650d6cb09b00437afb5af71e9c`
and installed in Local with a targeted `--no-build --pull never --no-deps`
update. Exact image labels and Runs health 204 were verified. Replaying only
the canonical keys then bound Calculator to existing Horde task
`96a58858-8655-4204-8f93-4d6bdba3cc62` and Notes to its original task
`42704d07-...`; Adam GET confirms matching IDs and non-null branch heads.
Horde task counts did not increase. PR206/PR207 CI reruns after integrating
new main remain pending, and this built image remains a checkpoint until their
final accepted trees are verified.

Calculator and Notes agent work reached tests but each exhausted three
implement attempts at read-only `.git/index.lock`. Local Deliver was drained
using its supported command; readback shows `draining=true`, both tasks
terminal failed, and zero active or uncertain attempts. Agent worktrees and
branches are preserved for supported recovery after Horde PR101's trusted
Docker Codex opt-in is validated. PR101's exact-head full Cargo suite, fmt,
clippy, and diff check passed; CI and release remain open. System commit
`0bfc267` adds the Local-only guarded account-pool reconciler and source-only
trusted-Docker Compose flag. Its full System checks passed. Live project
configuration for all three apps has no executor account pins, retains one
slot per project, and has two granted authenticated accounts; no Deliver
restart occurred. Existing Calculator/Notes released reservations prove Horde
can dispatch the alternate account after explicit unpin, while a new Run with
these updated defaults is not yet tested.

Horde PR101 then passed all 23 checks and merged at `acebcd14` with the tested
tree `2d08160c396b21120ae21c279fbcb0bbf529665a`; v0.6.18 was tagged
and its release workflow is running. Its exact native ARM64 candidate digest
`sha256:caca5fe9f35456deb28e649bd661acc98a13da09c38fa47ee4076d87ed416887`
was installed into drained Local Deliver with `--no-deps --no-build --pull never`.
The image revision matches the private build receipt, trusted Docker Codex
mode and nested Docker endpoint are active, no host socket is mounted, Horde
health/schema passed, and every other Local container ID stayed unchanged.

Calculator's preserved agent edit was recovered on its original Run in 5.2
seconds using supported `run_recover_step`, then reviewed, built, checked,
checkpointed, and previewed. Feedback against that exact commit produced a
*new agent-authored worker commit* `241be0ee6d0bef26fe62ba660b59efefcbf70980`
and integrated Run head `0e70f638075ca21f98c188eab7deea96ce97178e`;
the followup used no recovery. Eight tests passed, warm build/test/push took
2.5 seconds, checkpoint 4.7 seconds, and stable preview update/identity
verification 22.6 seconds. Release deployed the existing digest
`sha256:a5d2b5b97f15c71edc5f8225571221394b19134f252f7fc759a33bcc9d2dfaac`
in 0.413 seconds. WALGIT main merge commit `70720518` differs from the
built commit but has the exact reviewed tree; deployment health/identity and
idempotent replay passed. The worker trace confirms a completed command
containing both `git add` and
`git commit` with exit code 0, a clean worker worktree at `241be0ee`, and no
index-lock/read-only/EROFS marker. The first followup attempt conflicted at
integration; the second committed successfully without recovery. Notes
recovery has been cleared on its preserved Run.

Notes then recovered its original agent work, passed review and six tests,
and reached a healthy first preview on the same Run. One exact-commit feedback
round produced a second agent revision without recovery. Its final built
commit is `c0706b0810a00f3f60ec63a773403fc0d1861fbf` and immutable digest is
`sha256:e1ec33df28de7f547f40b5689e2eb65f9dc4849b5fe1dc08b1a2e1b381d875cb`.
Warm Docker build/test/push took 3.1 seconds, checkpoint 4.7 seconds, stable
preview update/identity verification 20.7 seconds, and existing-digest Release
0.647 seconds. WALGIT `main` merge commit `f1fd9625` differs from the built
commit and has the exact reviewed tree. Deployed health/identity passed; a
live Notes POST returned 201 and GET showed the persisted escaped content.
All three examples now have one initial agent change, one feedback-driven
revision, a verified preview, and a no-PR release of the reviewed digest.

Horde releases v0.6.17 and v0.6.18 are both published with 11 assets and
successful release workflows.

System commit `7e6baec` adds a supported read-only `verify-suite` gate. It
passed after the Foundry-to-Local Signals promotion and set Local
`end_to_end_verified=true` only after checking the pinned Signals digest, all
three live Adam release associations, WALGIT `main` commits and reviewed trees,
deployed `/healthz` and `/identity`, project-filtered Signals release events,
and 401 denial for foreign-project Bridge tokens. Evidence is in private
`local-first-post-promotion.json`. Corrected warm build through healthy preview
times are Hello 33.587 seconds, Calculator 27.782 seconds, and Notes 26.361
seconds; existing-digest deployments are 0.490, 0.413, and 0.647 seconds.
The 217-test System Python suite passed with Git signing disabled only for
temporary test fixtures because the host's 1Password signing agent failed.
The full System check at this exact head remains to run. Calculator and Notes
entered through Discover's HTTP API because the configured conversational
Anthropic account reported insufficient credit; actual Horde agents still
completed each initial change and feedback revision. Adam PR206/PR207 current-
head CI and their release remain open.

#### Prior checkpoints and blocker history

Horde PR98 source head `e96364bc835ae008c070c8ebb15fefbd5ac69394`
fixes the Local merge identity failure with a scoped service identity and a
regression test that failed before the fix and passed after. Foundry and Local
previously ran exact native Deliver digest
`sha256:9e9aa7978b7c2f6731e16b76293a5865b35c8ac65e175803381af2c1f42c38aa`
and matching bridge digest
`sha256:498726ee06781daa2486d58e2fa70c0c7b0b8a3d7b02c11549cac1c0548218fa`.
Targeted `compose up --no-build` installed them; image identities, bridge 2xx
health, and schema version 8/table were verified in both scopes. Foundry still
has two eligible accounts/two slots and is not drained.

Local Hello replayed the *same saved recovery key* successfully in 0.733
seconds. The agent worker commit is `04512d69…`; the original durable Run
branch advanced by a no-fast-forward integration merge `5f041db9…` with
verified tree `cf947cf3…`. The failed step is now succeeded and review is
pending. Local's sole authenticated and granted Codex account is at the
scheduler's 90% usage hold, with no active reservation; the review queue says
`no eligible authorized account capacity`. Read-only task inspection also found
that Hello's saved Run settings pin all five Codex executor roles to this
exhausted account, so a new Local account grant alone will not resume review.
The same guarded account-unpin operation needed for Foundry must apply to
Hello's existing Run. There is still no accepted checkpoint, preview, or release. Never
replace this Run or manually commit its work to pass the remaining gates.

Foundry Signals recovery still has a stable branch at `93f2428`, but its
pending review and planner followup cannot dispatch: the Run persisted
submit-time executor pins to the original Codex account, whose observed usage
is 90%. The newer account is eligible at project level but not for this older
Run. Horde has no supported task-settings rebind operation; neither project
pool activation nor `runtime resume` changes the saved task snapshot. A
project-authorized, quiescent, compare-and-swap same-Run rebind is needed in a
separate change. Do not edit Horde's database or start a replacement Run.

The operator signed into a third, distinct Codex account in the isolated Local
profile. Its managed account is `5f0a0238-9bdb-471c-a890-1c53ebe73c0c`,
owned by Hello and explicitly granted only to Calculator and Notes as well.
The credential is stored only in Horde's private account store; the staging
file was deleted. This account has not yet dispatched a worker. The existing
Hello Run is still pinned to the older account.

The scoped installations are still running. Foundry has two distinct Codex
accounts granted to its system project, two scheduler slots, and no executor
account pins; Local has one slot. Distribution of real work across both Foundry
accounts remains unproven. Do not grant the same upstream account as independent
capacity in Local.

Deliver recovery source is Horde commit `4a3caceecaf4891b36775e5e5bf5344d6aa236e8`
on draft PR98. The reviewed native ARM64 Deliver image is
`localhost:17350/system/deliver@sha256:dd6a1bee9ffec4dc15827e9dc00793db91e683243f8b7068aada689e3893806c`.
The matching bridge from System commit `254198d21209722e8d7fa941adf347c61dc8e5ce`
is `localhost:17350/system/deliver-bridge@sha256:048947d93b2b2fd71af84d9ee586ee20b3786ca5663d8df0aa43dc60c11d5d4b`.
Both images were installed in Foundry and Local with `compose up -d --no-build
--pull never --no-deps deliver deliver-bridge`. Exact container image identities,
bridge 2xx health, SQLite schema version 8, and the `run_step_recoveries` table
were verified in each installation. The earlier immediate 502 came from the
missing schema migration and is now eligible for an idempotent replay; it is not
evidence of a recovered Run. A targeted Adam Runs image for feedback routing is
healthy in both scopes at digest
`sha256:b669788fbd7e0922fe3fb5e3678e8afb2badbb0a982472139ab34f7f50d3a8bd`.

System commit `254198d` passed 206 Python tests, bridge Go checks, Helm lint,
OpenTofu validation, and 18 schema contracts. Horde PR98's focused migration
and management tests, Clippy, and formatting passed; the full local test suite
hit a parallel provider-login PID parsing race that passed in isolation. PR98
current-head CI is pending. Adam PR205 current-head CI is also pending.

Foundry Signals recovery succeeded in 21.3 seconds on its original Run branch.
The integrated branch head is `93f24289357c1681f370ea0620189d48a31d10ba`
with tree `7bcc315c2d78f05ef7305c563fe65cc8d53fc019`; receipt replay and
integrated-tree verification passed. The task still has review/planner steps,
so its preview and acceptance checkpoint are pending. Local Hello replayed its
*same persisted* recovery request on v8 but still returned bridge HTTP 502
after about 5.2 seconds. Read-only inspection showed a receipt in `committed`
phase with a worker commit and validated tree, an integration row still
`running`, and the Run branch still at its seed head. The source cause is the
integration Git worktree lacking `user.name` and `user.email`: recovery's
service commit supplies an identity, but its `git merge --no-ff` did not. This
failure is safely replayable after a scoped merge-identity fix and replacement
native Deliver and bridge images. Do not replay against the currently deployed
image. No new Run or operator commit was created.

The next live gates are the Horde merge-identity fix, Local Hello recovery
replay, and Foundry Signals first preview. Foundry has pending review/planner
steps with idle workers after recovery; scheduler progress is being checked.
Verify the new worker commit, integrated branch head, matching
tree, complete checks, and first preview before posting feedback. Then test
native same-Run feedback
revision, warm build, exact-digest Release promotion, and health. Calculator
and Notes still need their own agent Runs. Foundry must then promote one system
component into Local and Local must repeat the three-app suite. No live Run has
yet passed the full preview-to-release path.

PRs: System https://github.com/gethamster/system/pull/46 (draft), Horde
https://github.com/gethamster/horde/pull/98 (draft), Adam
https://github.com/gethamster/adam/pull/205 (browser isolation, CI pending).
The targeted Adam feedback fix is a local checked commit
`10ccdac97569769d5cb643683955af645f6fd4c2`, awaiting a separate PR after
PR205. The privately persisted Foundry/Local state, credentials, image locks,
build receipts, and Run identities are under
`/Users/andrew/.local/share/hamster-system/{foundry,local}`. Never print the
credentials or replace the two failed Runs with new Runs to pass the gate.

### Earlier checkpoint and blocker history

The operator authenticated a distinct second Codex account in an isolated
Foundry profile. It is enrolled and granted only to Foundry's system project.
Foundry's project database and TOML now allow two slots; all five executor
account pins were removed and the controller environment permits two slots.
The guarded activation drained and restarted Foundry Deliver only, then
resumed it. Local remains one slot. Two accounts are eligible; actual dispatch
distribution across both has not yet been observed.

Horde recovery PR98 is draft at
https://github.com/gethamster/horde/pull/98. The candidate Deliver image from
its reviewed branch was built natively and installed in Foundry and Local with
a matching bridge image, by targeted Compose recreation with no build. Both
bridge containers now have the trusted local recovery flag; both health probes
return 204. The two failed Runs and their agent-authored dirty worktrees remain
unchanged. A Local Hello recovery request was persisted before invocation and
replayed under the same key. Both calls failed immediately with bridge 502.
The precise source defect is that PR98 added the recovery receipt table under
`run::migrate` without incrementing Horde's SQLite schema version; existing
schema-version-7 databases therefore skip it. The Horde owner is adding an
upgrade migration and regression test. Hold both recoveries until the new
native image and bridge are rebuilt and installed. No agent-authored commit,
example artifact, preview, or release has been accepted yet.

Adam browser-isolation PR205 is still waiting for queued CI shards. A separate
Adam change is being prepared so feedback targets the exact implement worker
through scoped Horde inspection instead of broadcasting to every worker.
Foundry and Local acceptance drivers now observe native same-Run followups and
have an idempotent `add_steps` fallback for a feedback revision. The System
bridge source allows `add_steps`; the currently deployed bridge image predates
that source change. System PR46 remains draft. System source tests passed 188
Python tests before the latest pool, feedback, and bridge changes; rerun the
full check on the final source before shipping.
