# Readiness and release gates

The Kubernetes install is only one layer of readiness. The stack is not ready
for public use until every gate below is demonstrated on the pinned images.

## Current blockers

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
replay. A real Foundry browser chat has produced a server-side Run, but its
browser creation receipt remains unconfirmed. Its initial planner failed on an
access-only credential; a normal resume through the existing account pool
completed planning, implementation, review, and the initial preview. Fresh
model submission in each Local application conversation remains required.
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

The source implementation is merged in System PR51/52, Adam PR208, and Horde
PR103/104/105. Adam 0.1.7 and Horde 0.6.22 are published with verified release
artifacts and successful release checks. Foundry's upgraded endpoints and API-applied
preview policy are healthy. Browser sign-in and server-side submission of a
fresh Foundry Run passed; the original model stream confirms the successful
`submit_run`. Its automatic initial canary preview is healthy; the browser
creation receipt remains pending. Adam PR209 merged the live usability and creation
response repairs after all nine current-head checks passed. One unchanged
sandbox bootstrap required a bounded successful retry. Foundry runs the verified
Discover image from that merge; all eight health endpoints passed after a
quiescent upgrade. The 0.1.8 release passed all six jobs, and its Mac ARM archive
checksum and executable version were verified. Authenticated live UI
verification remains pending. The current browser tab is signed out; sign-in is
required to reconcile its pending creation receipt and give browser feedback.
Foundry's current form expects the installation token despite its Google
sign-in label; authentication remains a handoff gate.

The definitive isolated fault suite passed all four groups on the final
digest-pinned images, with runtime identity verification and 92.57% fault-module
line coverage. Local has not been upgraded, and the three fresh browser cycles
have not passed. Foundry's original planner failed because its selected
access-only account required owner renewal. The same existing secondary
account now has a versioned controller-owned refresh credential; its grants,
provider configuration, capacity, and quotas are unchanged. The latest owner
login export matches that secondary provider identity; neither
credential changed during the audit. Optional primary maintenance awaits
clarification and does not block the recovered Run. The Run has no account pin;
a normal resume through the existing pool preserved its branch and attempt history.
Planning, implementation, and review passed. The controller automatically
validated, published, and checkpointed commit `cf1536c` / tree `9c7bc75`.
The resulting current preview's digest, runtime identity, and requested
`Cache-Control: no-store` behavior were independently verified. An authorized
conversation-snapshot read reconciled the original stored submission without
creating another task. This does not substitute for browser receipt recovery
or feedback. No acceptance or release has occurred. Preserve the original
account pool and complete the same Run's browser feedback and distinct revised
preview before upgrading Local. See [current evidence](local-progress.md#current-work).

Operational visibility is a separate open gate. Signals' trusted incident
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
and MCP version were verified. Installation remains blocked because the signed
manifest declares `schema_max=10` while the binary uses Store schema 11.
0.6.23 is not qualified for upgrade; a 0.6.24 compatibility metadata and native
publication gate fix is in progress. The published tag and artifacts remain
immutable. The final local suite passed 967 tests across 83 suites with zero
failures and three existing ignores; new drain code has 82.92–95.32% line
coverage. Admission requests are frozen before POST dispatch, and drain holds
until uncertain reservations are reconciled in the source implementation;
live Foundry verification remains pending.

System PR56/57 merged as `c2d900e` and `c025558`; PR58 merged the final helpers
as `f50eec3`, and that native System CLI is published to the host. System's full
check and security review passed. The current publisher source validates
automatic image inputs before a fresh pre-admission
probe returns and before publication; cached artifacts that were never published
require a rebuild. Publisher and recipe line coverage is 84.77% and 99.31%,
respectively. The published native
0.6.23 overlay and Signals image passed an isolated transport fixture with an
explicitly SQL-seeded outbox, lost acknowledgment replay, exporter and Signals
restarts, 409 holds until explicit API retry, and one finding per synthetic
identity. Source association and exporter-only token isolation passed without
starting a daemon or model worker. All owned fixture resources and tokens were
removed. This does not establish live controller failure capture or qualify the
0.6.23 release for upgrade.

Foundry's stopped writers allowed a consistent private schema-10 backup with
passing integrity. The backup retained one legacy admission intent, with no
running or uncertain attempts, allocations, active publications, or pointer
reservations; Signals WAL and SHM files were preserved. Because installation was
blocked, the same old containers and immutable environment were restarted.
Horde 0.6.22 resumed with zero active work, two slots, and drain disabled; all
eight health endpoints and the existing preview were healthy. No migration,
new pins, or telemetry API enablement occurred. The desired producer grant and
detection rules remain prepared with the observation pipeline disabled; Local
is untouched. Verify a qualified release before any migration or upgrade, then
prove the original Run's failures correlate in Signals. Google Cloud CLI
authentication is working. Automated service liveness, dead-controller detection,
and host/control-plane recovery still need their own evidence. Browser sign-in,
receipt recovery, feedback, acceptance, release, and all three Local browser
cycles remain open; these changes permit no automatic acceptance or release.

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
restart/pressure/reuse, and browser authorization/uncertain reloads. Passing
component tests alone does not close these live gates. Unavailable model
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
