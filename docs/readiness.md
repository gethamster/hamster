# Readiness and release gates

The Kubernetes install is only one layer of readiness. The stack is not ready
for public use until every gate below is demonstrated on the pinned images.

Studio and the native agent now have source locations under `apps/studio` and
`apps/agent`. The source import, Studio naming, and composition-directory changes
do not qualify new application artifacts or constitute an installed cutover.
Preserve the exact source/image and identity boundaries attached to each receipt
below; production sign-in and end-to-end gates remain required.

## Current blockers

The Foundry/Local browser milestone is complete under
`browser-local-v2-0628-final`: all three fresh conversations, both preview
revisions, browser acceptance/release and aggregate artifact/runtime/Signals
verification passed. The same-pinned four-group fault suite and both
installations' browser isolation checks pass. This clears the local milestone,
not the unrelated production/cloud gates below. Private receipts are
`local/acceptance/browser-local-v2-0628-final.json` and
`local/acceptance/browser-local-v2-0628-final-browser-suite.json`, recording
`end_to_end_verified=true`, Foundry key `signals-accept-001`, and verified
cross-project bridge denial. Host acceptance refreshes the private fixture port
after restart; regressions, System checks, coverage and independent review pass.

- Concurrent component delivery has shipped its registration boundary.
  [Horde PR111](https://github.com/gethamster/horde/pull/111) supplied the
  qualified 0.6.26 foundation; both installations now run qualified 0.6.28.
  [System PR63](https://github.com/gethamster/system/pull/63) merged at
  `8ba701482951d0de0fc139f8ecb1486a855a6d2f`; the native CLI and packaged
  helpers are installed. Source checks, changed-component coverage above 80%,
  and the actual isolated native producer/consumer boundary passed. System's
  native assembly attempt remains held for a declared write-scope violation;
  the reviewed host implementation shipped without claiming that task complete.
  Qualified component publisher recipes, browser grants, new-project Signals
  export, and Discover/Release/Signals general administration remain separate
  gates. Foundry permits two runtime slots, but only the refresh-capable
  `foundry-codex-secondary` account has verified current model execution.
  The expired original account's grants are withheld from the operator project
  and original System project pending renewal; the secondary account's one-slot
  limit is unchanged. Preserve the original Signals canary and Local's one-slot
  browser sequence. See
  [current component delivery evidence](local-progress.md#concurrent-component-delivery).
- Adam 0.1.4 and its Runs sidecar are deployed at `https://adam.horde.sh`.
  The certificate, Google web-client Secret, explicit invitation, model Secret,
  and pinned images are configured. Private and public probes passed anonymous
  and malformed-session denial, invalid callback/logout denial, the exact
  Google PKCE redirect, and rejection of a real Google token for the CLI client.
  Invited Safari login, sign-out, and signed-out reload now pass. The provider
  request now succeeds, including owner metadata. A real
  0.1.3 browser chat showed an empty assistant bubble. The deployed 0.1.4
  repair makes message parts reactive; all 15 production-bundle browser
  regressions and nine CI checks passed. The two native images passed source,
  digest, platform, runtime, and access-denial checks before an image-only
  rollout. Both live containers are ready with zero restarts, and the spec,
  volumes, Service, and Secret references were verified. Controlled Safari
  replies, remembered context after reload, signed-out reload, normal Google
  sign-in, and a new reply after sign-in passed. Conversation isolation and
  project-scope canaries remain required. The scoped
  [Adam deployment](adam.md) does not change whole-stack readiness.
  Set `full_conversation_host_ready` only after anonymous `/eve/v1/info` is
  denied, an invited browser session or correctly issued OIDC bearer gets 200,
  and that identity can access only its granted project-scoped Runs. The
  installer rejects the gate by default; pod readiness does not prove it.
- The example lock now pins the private ClickHouse image as well as the
  published products, WALGIT, bridge, and AX images. Install ClickHouse and
  prove a Signals write/read canary before relying on observation ingestion.
- The AX controller was rebuilt from the supported upstream revision with
  Horde's recorded base-template patch; the AX server was rebuilt from clean
  upstream source. Both passed their Go tests, were published by Cloud Build,
  and rolled out on GKE. The controller and server report one available replica,
  and the private AX server health endpoint returns `ok`. Authenticated worker
  enrollment and scheduled Docker/Compose canaries passed on 2026-09-26. The 30 GiB cache admission/cleanup/recovery canary also passed. Critical
  process suspension, worker loss, and shared subscriptions remain.
- Bundled WALGIT has a pinned image, GCS bucket, and Workload Identity grant,
  but still needs OIDC config and Secrets and a policy canary.
- The single-replica ClickHouse chart is installed on `horde-fleet`. A temporary
  Signals pod in `hamster-system` wrote and read an observation through the
  private Service. A permanent Signals deployment still needs tenant
  credentials. The installer checks ClickHouse's Service type, ready endpoints,
  and pod image, but not application health.
- WALGIT per-repository `protect` policy must block Run force pushes and reserve
  `main` updates for Releases. Its default permits any writer to move refs;
  the installer cannot verify future repo policy or principal mapping. Run the
  [WALGIT policy canary](walgit.md) before native promotion.
- Horde's daemon has a Unix control socket and an optional mTLS gRPC federation
  listener on port 7443. Networking is disabled by default, and the direct
  provider requires a concrete bind address. The chart resolves the current
  Pod IP, resolves the private Service IP for worker enrollment, and stages TLS
  keys in a volume mounted only by Horde. The private `ax-enrollment` canary
  enrolled `ax-5` and completed a scheduled Docker build, Compose HTTP test,
  and Git commit. Opt-in Kubernetes API tunnels bind to pod-local loopback
  and grant access to exactly two configured control-plane pods. Readiness
  checks the Unix socket and a bounded TLS handshake; authenticated worker
  capability readiness proves the separate enrollment path. This is a private
  execution canary, not the complete branch-based Run or tenant installation.
- Existing Secrets must provide both Adam containers' matching OIDC and project grant settings,
  the private Horde bridge tokens, and the shared acceptance/checkpoint HMAC
  keys. Adam Runs must also hold the matching Releases API token for its
  preview and promotion client. The installer checks matching values
  without recording them; Signals never receives this token.
- The connected AX worker must pass the remaining [AX gates](ax.md),
  including shared grants, budgets, disk pressure, and worker-loss reconciliation.
  Public Adam DNS/TLS and GCP deployment access are configured.
  Tenant-owned Cloud Run targets still need their owners' identifiers and grants. The
  [Releases target setup](releases.md) requires target-scoped build/deploy IAM
  and a live digest/health canary; preflight checks account existence and the
  Releases GKE Workload Identity binding, not effective cross-project rights.
- The Horde control port admits only the configured AX WorkerPool and
  Substrate egress pods. Other runtime peers need an explicit reviewed network
  policy change and private routing; they are not implicitly admitted.

## Published integration artifacts

Signals 0.1.4 and the structured-error Delivery bridge are published and pinned
from accepted sources. Both native Jobs and locks were cleaned up, and separate
manifest/config-only reuse checks passed. The exact Signals image passed a
private GKE producer write/operator read canary with replay, conflict, and scope
denials. The bridge image used a read-only mount of the existing Delivery data
volume on the same node to verify health, matching CLI, structured denials,
correlation, scope rejection, and an authenticated read-only task summary. Its
pod was not selected by the live Horde Service. Both temporary pods/Secrets
were removed; the original Horde pod identity and readiness were preserved.

These are published-artifact canaries, not rollouts. The live bridge still uses
its earlier digest, permanent Signals is absent, and module TLS and system
collection remain gates. See [observability](observability.md) and the latest
[handoff checkpoint](handoff.md).

## Next integration gates

Choose module storage using the
[reasoned storage direction](identity-and-transport.md#storage-direction).
There is no blanket SQLite migration requirement. The current products and
installer still use SQLite paths; Discovery also has an existing PostgreSQL
workflow backend to evaluate. Any chosen port needs service-owned changes and
real transaction/idempotency tests before configuration changes. Discovery
workflow and Runs databases must remain separate on a shared PostgreSQL server.
Filesystem repositories and caches remain necessary after a metadata migration.

Use the agreed Discovery, Delivery, Releases, and Signals boundaries in
[identity and transport](identity-and-transport.md). Align their HTTP contracts
before granting wider agent access. Discovery hosts most agent-facing MCP
connections; each destination still owns state and checks authorization.

Discovery now implements human-authorized chat submission through `submit_run`.
It resolves the approved repository server-side, preserves Thread/Brief and
idempotency identity, and records Delivery's authoritative Run and branch.
Component checks and disposable fixtures cover scope denial and lost-response
replay. A real Foundry browser chat produced a Run; browser retry subsequently
confirmed the original creation receipt, and browser feedback produced a distinct
reviewed revision on that same branch with a healthy automatic preview. Failed
account attempts were retained. Local provider login now works, and a fresh Hello
conversation confirms model submission. The Hello feedback review repair is
installed and all three final browser cycles passed.
Keep the Signals-only action-intent credential separate from human submission.
The cloud scoped-pair
installer's downstream-credential extension remains a separate reviewed gate.
Prove project denial,
repository-substitution denial, identical retry after a lost response, and
changed-content conflict for that installation before live scheduling.

Provision permanent Signals and its operator-owned system telemetry scope.
Verify that module and worker observations correlate across a Run, operators
can investigate, tenant users cannot read system observations, and a Signals
outage does not block module operations. Any finding-triggered work must pass
explicit policy; telemetry does not grant release authority.

## Whole-system acceptance

The Foundry/Local browser milestone requires three fresh conversations for
Hello, Calculator, and Notes, each with a confirmed model `submit_run`, two
distinct agent revisions on one Run branch, healthy previews, and explicit
browser acceptance and release of the revised checkpoint. Deliver must build
and sign checkpoints automatically. Manual build/checkpoint commands or API
submission in place of chat do not satisfy this gate.

This gate now passes under frozen key `browser-local-v2-0628-final`. Each
application has a confirmed browser/model Run association, distinct initial and
feedback agent revisions on the same branch, feature-verified automatic previews,
explicit browser acceptance/release, and matching reviewed tree, Release merge,
deployed image, runtime identity and Signals. The aggregate verifies Foundry key
`signals-accept-001` and cross-project bridge denial. Private receipts
`local/acceptance/browser-local-v2-0628-final.json` and
`local/acceptance/browser-local-v2-0628-final-browser-suite.json` record
`end_to_end_verified=true`. See the exact identities and retained failure
history in [current browser evidence](local-progress.md#current-browser-and-failure-evidence).

Foundry and Local run qualified Delivery 0.6.28 at
`localhost:17350/system/deliver-feedback-tools-0628@sha256:a3bdabe42db9c21e63f1c14ddc854177b9d0b8bae9a12405dcd8aec88792dc23`,
Discover 0.1.10 at
`localhost:17350/system/discover-browser-0110@sha256:ca2c315813cd8c93fafd70b32ea2975c1c9d2e50ea01f04973827a7e41876091`,
and the qualified Runs 0.1.7 digest
`sha256:190037f9d24bed2a81dd29bfdd416ee56d589054985122cb1a9fc01b66000c7f`.
Quiescent upgrades retained consistent backups, app data and two/one slot
capacities. Both installations' final loopback health and browser isolation
checks pass. Generic `local status` is a liveness report and independently
returns `end_to_end_verified=false`; the authoritative browser receipts supply
the verified canary result. Health is not a substitute for those receipts.

The same-pinned `browser-local-v2-0628-faults` suite passed all four disposable
groups; receipt owner `system-fault-50e3fe1f304a3cc08ab9e9dca4e4b0d4` was
reconfirmed `succeeded`/`verified=true`. The six app revision qualifications
passed 77 units and 394 real HTTP requests, including 210 disposable note-seeding
writes; these are requests, not 394 distinct scenarios. All combined coverage
gates exceed 80%. No manual app build/checkpoint or direct API chat substitution
was used. Local-generated OAuth enrollment and scoped one-slot execution are
working, without copied Foundry/host credentials or increased limits.

The host observer restart-port fix has verified RED/GREEN regressions, four
feature tests, 15 browser-component tests, full `./scripts/check.sh` and an
independent review clear of high/critical findings. Coverage is 23/23 changed
lines (100%), origin helper 21/21, and full-file 92.59% lines/85.60% regions.
This host verification fix requires no new product release or image pin.

The in-app browser blocks Calculator's plain-text arithmetic response; browser
controls and native HTTP feature checks are recorded distinctly. Chat `get_run`
still derives scope from model input rather than the verified session scope used
by `submit_run`, so conversational status usability remains a follow-up. Earlier
observer timing failures, the discarded contradictory Hello Run and private
fixture failures remain in [progress history](local-progress.md). These limits
do not change the verified receipt and do not clear unrelated cloud, production,
component administration or control-plane recovery gates.

The following records preserve prior release and telemetry qualification.
They do not replace the current installation and browser evidence above.

Live historical worker-failure correlation is now verified; broader operational
visibility remains a gate. Signals' trusted incident
detection and pinned packaging are merged in PR10/11. Signals 0.1.5 from source
`746992c822b6f252ae51866de89ad66f0e6eb709` is published for native ARM64 and
GAR AMD64. Isolated incident fixtures passed on both actual published images
and were fully cleaned up; the ARM64 fixture separately proved acknowledgment
replay and ClickHouse recovery, which the AMD64 fixture omitted. Neither
fixture establishes ingestion of the original live Foundry Run.

Horde PR106 supplies structural failure capture and scoped diagnostics, with
transport credentials isolated from model workers in a separate exporter. Its
merge is `9d1c51152ae032345e1cabe9c383b2ebb14c98fd`; all 12 current-head CI
checks, Website checks, and CodeQL passed. Tag `v0.6.23` binds that merge, and
release workflow `36763994440` passed all 17 jobs and published 11 assets. Its
signature, trusted key, Mac ARM checksum and binary version, and public website
and MCP version were verified. Installation of 0.6.23 remains blocked because
its signed manifest declares `schema_max=10` while the binary uses Store schema 11.
0.6.23 is not qualified for upgrade. Published tags and artifacts remain immutable.
Horde PR108 merged as `d4b9c20`, and `v0.6.24` published 11 assets through release
workflow `36773001834`. Its trusted key, signature, Mac ARM checksum and binary
version were verified. The signed manifest still declares `schema_max=10` for
tagged Store schema 11, so 0.6.24 is also not qualified for upgrade despite all
17 release jobs passing. PR109 merged as
`9bfac6bed3f36313a17e4f0eff324f9933cad933`. Local validation passed 976
Rust tests across 84 suites, 18 installer tests, 241 website tests, formatting,
Clippy, and check/build validation. Audit found no vulnerabilities, security
review was clear, and release-script coverage is 92.59%. Horde 0.6.25 is published
from that merge with all 17 jobs in workflow `36776828634` passing. Its trusted
key, signature, Mac ARM checksum and binary version, compiled schema range
2–11, metadata checks without creating state, exact-tag signed update check,
public manifest, and MCP version were verified. 0.6.25 qualified for upgrade
and ran in Foundry with Signals 0.1.5 and the matching bridge before 0.6.26.
The PR106 local suite passed 967 tests across 83 suites with zero
failures and three existing ignores; new drain code has 82.92–95.32% line
coverage. Admission requests are frozen before POST dispatch, and drain holds
until uncertain reservations are reconciled. Foundry's original legacy
reservation was reconciled through the normal status path; the disposable
drain-fault suite remains separate evidence.

System PR56/57 merged as `c2d900e` and `c025558`; PR58 merged the final helpers
as `f50eec3`, and that native System CLI is published to the host. System's full
check and security review passed. The current publisher source validates
automatic image inputs before a fresh pre-admission probe returns and before
publication; cached artifacts that were never published
require a rebuild. Publisher and recipe line coverage is 84.77% and 99.31%,
respectively. The published native 0.6.25 overlay and Signals image passed all
11 isolated transport checks, including exact source and native schema
compatibility, with an explicitly SQL-seeded outbox, lost acknowledgment replay,
exporter and Signals
restarts, 409 holds until explicit API retry, and one finding per synthetic
identity. Source association and exporter-only token isolation passed without
starting a daemon or model worker. All owned fixture resources and tokens were
removed. Live historical failure capture was verified separately below.

Before the 0.6.25 installation, Foundry's stopped writers allowed a fresh
consistent private schema-10 backup with passing integrity. The backup retained
one legacy admission intent, with no
running or uncertain attempts, allocations, active publications, or pointer
reservations; Signals WAL and SHM files were preserved. Private before-migration
and post-migration backups were retained. Schema 11 integrity passed with zero
running or uncertain attempts, unresolved allocations, active publications, or
pending preview reservations. A read-only GET verified the original reservation's
exact identity and released state without changing Horde's database; normal
controller reconciliation subsequently recorded that state.

Runtime image identity matched the qualified Delivery overlay, Signals, and
bridge. Only the separate exporter has the read-only telemetry mount, with no
exposed ports or Docker socket; the controller and setup service have no telemetry
mount. Explicit API setup enabled project-scoped capture from cursor zero and
delivered ten real historical failures with zero pending or held items. The
original Run's event 340 produced one outbox delivery and one finding with the
original Run, Thread, Brief, and project association and reason `attempt_failed`.
The observation does not identify the historical authentication root cause;
credential diagnostics remain separate evidence. A
controlled exporter/Signals restart preserved the same finding and observation,
and repeating setup had one effect. Account identities, grants, reservations,
usage, and reset values were preserved; the provider observation timestamp
refreshed normally.

Horde 0.6.25 resumed with zero active work, two slots, drain disabled, and zero
pending preview reservations. All eight health endpoints and the original
preview passed; its JSON response and `Cache-Control: no-store` were preserved.
Other image pins were preserved, and Local was untouched at that checkpoint.
Google Cloud CLI authentication worked. Automated service liveness,
dead-controller detection and host/control-plane recovery still need their own
evidence. Later Foundry sign-in, receipt recovery and feedback passed as recorded
above; all three final Local cycles passed. These changes permit no
automatic acceptance or release.

Use the `browser-local-v2` acceptance observer to attach to an existing browser
session/Run and verify the source tree, Release merge, immutable digest,
runtime identity, feature behavior, and Signals correlation. Legacy scenarios
remain available. A selectable `--foundry-key` identifies the actual Foundry
evidence; its compatibility default is `signals-accept-001`.

Run fault tests only against disposable repositories, Runs, service instances,
data volumes, and deployment targets using the pinned product images. Required
evidence covers interrupted workers and account reservation release, repeated
original keys after lost responses, changed-content conflicts, stale Run/main
heads, failed health with same-artifact recovery, admission contention/expiry/
restart/pressure/reuse, and browser authorization/uncertain reloads. The current
pinned disposable suite above satisfies these bounded failure gates; component
tests alone would not. Real browser cycles remain separate. Unavailable model
capacity remains a blocker and must not be replaced by direct submission.

This milestone is limited to Foundry and Local. Loopback preview links are
validated against an exact installation allowlist and receive no Discover
session cookies. Public preview ingress remains subject to the separate gate
below. Production installation remains blocked until all applicable gates pass.

Run the same contract suite against an external Git remote and WALGIT. A Run
must keep one branch through multiple feedback rounds and authorized fast-forward
pushes. Preview must show the exact verified commit and OCI digest. A preview
failure must preserve the branch and feedback. Release must hold if the Run or
`main` head changes, retry idempotently after an unknown response, and deploy the
reviewed digest. The accepted release closes the Run.

The first public preview must use a per-Run hostname routed through Adam to a
private Cloud Run service. It needs project-scoped OIDC authorization, a Cloud
Run identity token on the upstream request, TLS, and cookie/redirect isolation
between Runs. Static assets, POST requests, and WebSockets must work. Adam Runs
currently records a preview URL but does not implement this reverse proxy, so
no preview should be presented as a working public deployment yet.

Exercise two tenants sharing provider accounts, including grants, budgets,
worker loss, uncertain reservations, and disk pressure. Confirm Signals can
create a finding linked to a Thread and trigger routine work only under policy.

AWS is gated on a separate EKS proof for AX, nested Docker, object storage,
cache pressure, and isolation. No VM fallback or cross-cloud live replication is
part of this version.

## GitHub interoperability gate

GitHub synchronization stays disabled until a private tenant canary proves
branch and pull-request imports preserve Git object IDs without changing Run
branches or WALGIT main. Verify Horde integrates the imported base head before
checkpoint validation and that a healthy native release publishes its exact
merge commit and immutable release tag to GitHub.

Verify tenant-scoped status reads and authenticated retries, credential scope,
protected-branch holds, concurrent GitHub changes, conflicting tags, restart
recovery, lost responses, and partial publication. Retries must not rebuild or
redeploy. Prove authenticated human WALGIT access and reserve the imported
namespace for the synchronizer while keeping main updates exclusive to
Releases. A successful Helm rollout does not satisfy these gates; follow the
[Releases synchronization runbook](releases.md#github-and-walgit-synchronization).
