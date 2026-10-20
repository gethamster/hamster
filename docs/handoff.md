# GCP system handoff

The Horde execution canary was rechecked on 2026-09-26. Older product image
and ClickHouse observations below retain their original 2026-09-24 snapshot.
This is a handoff snapshot, not a readiness certificate. Recheck repository
heads, Kubernetes state, and the [readiness gates](readiness.md) before acting.

## Mission and decisions

Build one GCP installation from five independently runnable repositories:
[Discovery (Adam)](https://github.com/gethamster/adam) for Threads, Briefs, Goals,
feedback, and human interaction; [Delivery (Horde)](https://github.com/gethamster/horde) for durable Runs
and scheduled sandboxes; [Releases](https://github.com/gethamster/releases) for
checkpoint verification and promotion;
[Signals](https://github.com/gethamster/signals) for telemetry and policy-bound
work requests; and [system](https://github.com/gethamster/system) for pinned
composition and installation. WALGIT and AX are dependencies. Studio is outside
this system.

One Run owns one durable, project-scoped Git branch for one Brief. People can
review a verified commit, leave feedback against its exact file and line, and
push authorized fast-forward changes. Horde reconciles and revalidates the
branch. Releases selects an accepted commit and OCI digest, checks the expected
`main` head, then deploys that same digest. A verified release closes the Run.
Product promotion must not depend on a PR or a GitHub-triggered workflow.

Andrew wants GCP first. Do not work on AWS, high availability, or storage
recovery. Existing snapshots and buckets may remain but are not readiness
gates. Use the Google Cloud CLI only; never open a browser for GCP, including
authentication. If CLI authentication expires, ask Andrew to run
`gcloud auth login` himself. Do not put credentials, local image locks,
Kubernetes Secrets, state, databases, or transcripts in Git. Repository changes
follow the standing tested PR, merge, and established release workflow.

## Where to work

| Repository | Local checkout | `origin/main` at this snapshot |
| --- | --- | --- |
| system | `/Users/andrew/code/system` | `7c47dc5a63f0220ae51cb7265a0dc438e7841b1a` (before storage follow-up) |
| Adam | `/Users/andrew/code/adam` | `8a8e63fa1fd508d64ce605f39f7b1343bcb424d7` |
| Horde | `/Users/andrew/code/horde` | `18718650381a2ed0de82d6ec2bc39ccd25ad9ba8` |
| Releases | `/Users/andrew/code/releases` | `f16ca38b1d6aeeb393255d37ee72ed6a636593ce` |
| Signals | `/Users/andrew/code/signals` | `625035f4935333263f3b9accac24c759845f393e` |

Fetch `main` in each repository before use. The
[example image lock](../distribution/images.lock.example.json) pins published digests, not
necessarily each repository's newest commit. Adam's pin precedes a merged test
isolation change; Signals' pin precedes a documentation-only change. Keep an
image's source revision tied to the image that was actually published.

The GCP project is `horde-fleet`, the zonal cluster is `horde-workers` in
`us-central1-a`, and its exact Kubernetes context is
`gke_horde-fleet_us-central1-a_horde-workers`. Pass `--project=horde-fleet` to
`gcloud` and `--context gke_horde-fleet_us-central1-a_horde-workers` to
`kubectl`. At this snapshot, CLI authentication was active; verify it again on
resume. Switching Codex accounts does not supply GCP or GitHub authorization.

## Verified live state

- `ax-system` has one ready AX controller, one ready AX server, one ready Redis
  StatefulSet, and six ready `horde-ax` WorkerPool pods. `ate-system` has ready
  API, controller, network, atelet, and PostgreSQL pods. These checks establish
  pod readiness. The separate Horde execution canary below proves one
  authenticated worker and scheduled Docker capability.
- `hamster-observability` has a private ClickHouse Service and a 1/1 ready
  single-replica StatefulSet, pinned to
  `clickhouse/clickhouse-server@sha256:42acb460c63b4e76b64bea7798b9e414178d59ef42eb92e86fe2abf7ceb6c51c`.
  Its 50 Gi volume is bound and its ingress policy admits Signals pods in
  `hamster-system`. Helm release `clickhouse` is deployed at chart version
  `0.1.0`, revision 1. The live manifest matched the merged chart.
- A temporary Signals pod using the pinned product image in `hamster-system`
  wrote an observation through the private ClickHouse Service (HTTP 202) and
  read back the same observation ID (HTTP 200). The canary pod and Secret were
  removed. `hamster-system` now retains the private Horde canary described below.
- Helm release `ax-enrollment` in `hamster-system` retains `horde-0` at 4/4
  ready, its private bridge and two loopback tunnel sidecars, and the existing
  network/environment/bridge Secrets. Its PVCs are `data-horde-0` (1 GiB)
  and `repos-horde-0` (5 GiB). Inspect nonsecret values with
  `helm --kube-context gke_horde-fleet_us-central1-a_horde-workers get values ax-enrollment -n hamster-system`.
  Keep these resources for the next private integration step.
- Project `ax-canary` (`723c7e3e-9cc6-4cc6-afc9-b242c6161fde`) has authenticated
  worker `ax-5`, resource `horde-ax-5-c282730f4ebc`, running Horde 0.6.12.
  Its profile has two CPUs, 4 GiB memory, one slot, gVisor, Docker, and Compose.
  Scheduled task `b44fd62a-0977-41e7-80de-6104e8e89e18` succeeded without
  model-provider calls; it built an image, tested a Compose HTTP service,
  and committed the receipt. See [the execution evidence and fixture](ax.md).
- Image fetching required repository-scoped reader access for Workload Identity
  principal `ate-system/atelet`; the node's reader grant alone was insufficient.
  The live grant now matches the OpenTofu definition. Horde listener readiness
  also checks TLS because a healthy Unix socket hid failed key loading.
- Scheduled cache task `c2a07e32-c414-40ee-a04d-d363515cccd5` allocated 30 GiB
  inside AX and proved zero-capacity admission, a queued task with no attempts,
  a successful bounded cleanup hook, and automatic task completion afterward.
  The disposable cache and daemon were removed. This used a separate daemon
  inside AX; active-process suspension and the worker-loss path remain unproven.
  The 1 GiB controller metadata volume now uses 128/256/512 MiB minimum,
  warning, and recovery thresholds; its status is healthy. Keep larger worker
  reserves for development caches.
- Early attempts `ax-1` and `ax-2` failed key parsing without allocating AX
  resources. `ax-3` failed its image pull and remains uncertain while its AX
  actor deletion is pending. Keep the durable records and reconcile provider
  state before retrying cleanup. `ax-4` was destroyed; `ax-5` remains active.
- Adam, Horde, Releases, Signals, and WALGIT have published image pins in the
  system lock. Their presence in GAR does not mean the five-product stack is
  deployed. There is no public Adam host or live tenant release canary yet.
- [System PR #8](https://github.com/gethamster/system/pull/8) merged the private
  ClickHouse chart and removed recovery from the gates;
  [system PR #9](https://github.com/gethamster/system/pull/9) recorded the
  in-cluster canary. [Signals PR #7](https://github.com/gethamster/signals/pull/7)
  removed its backup prerequisite. System `./scripts/check.sh` passed after
  PR #8 (11 tests, Helm lint, OpenTofu validation, and contract checks), and
  Signals PR #7 CI passed. No system release tag or workflow is defined; do
  not invent one.

## Dependency-ordered work

Keep the system repository's [readiness list](readiness.md) current as each
canary passes. Give each product agent ownership of its own repository and
send cross-service contract changes to the system integrator immediately.

1. **Horde and AX:** Preserve the working private canary and recheck `ax-5`
   authenticated capability readiness before using it. Enrollment, scheduled
   Docker build, Compose HTTP test, Git commit, and result retrieval passed.
   The command fixture is `packages/system/tests/fixtures/ax-docker`; use simulated executors
   for infrastructure checks. Complete two-tenant subscription grants and
   budgets, critical process suspension, cooperative agent cleanup, worker loss,
   uncertain reservations, and durable Run branch reconciliation. The 30 GiB
   cache admission/cleanup/recovery canary passed; see its receipt in `ax.md`. Reconcile
   the failed `ax-3` actor deletion without deleting authoritative records.
   Exact tunnel pod names must be refreshed if AX or the router replaces its
   pod. See [AX gates](ax.md).
2. **WALGIT source policy:** Configure private OIDC, the GCS identity, and
   Secrets. For each repository, prove an authorized fast-forward Run push,
   rejected force push, rejected human `main` update, and accepted Releases
   fast-forward `main` update. Provide an authenticated path for human branch
   pushes. See [WALGIT policy](walgit.md). External Git can support the first
   end-to-end Run while WALGIT policy is being configured.
3. **Releases target:** Supply a tenant-owned GAR repository, Cloud Run target,
   build/deploy/runtime identities, and effective IAM. Prove a private preview
   from a validated checkpoint, digest identity, expected-head holds, lost
   response retry, and healthy promotion of the reviewed digest. See
   [target setup](releases.md). A ready Releases pod or existing service
   accounts alone do not prove the target permissions.
4. **Adam interaction:** Deploy the first conversational Adam agent and Runs
   API with matching OIDC and project grants. Prove anonymous 401, invited 200,
   and cross-project denial. Complete commit-aware feedback and the per-Run
   authenticated preview route to private Cloud Run, including assets, POSTs,
   WebSockets, and cookie isolation. Do not label a stored preview URL a public
   working preview until this route passes its canary.
5. **Signals and integration:** Deploy Signals permanently with tenant-scoped
   tokens and the existing ClickHouse Service. Prove a finding linked to a
   Thread can request routine work from Adam only under explicit policy;
   Signals must not receive a Releases credential. Run the full branch,
   feedback, preview, acceptance, and promotion contract suite with external
   Git, then WALGIT. See [observability](observability.md).

The system installer currently fails closed until the full public Adam host,
OIDC settings, invited subjects, and matching Secret values are configured.
Independent code and private canaries can continue while those inputs are
missing. Do not flip `full_conversation_host_ready` based on a readiness probe.
The tenant Cloud Run identities and target project also need explicit values
before a live promotion canary. Ask for those identifiers and grants, never
secret values in chat.

## Google login and ClickStack continuation, 2026-09-26

System PR17 merged as `8f0746a2307ad8fab7890b4df78eae56cd6966bd`, adding the
optional Google browser-login Secret/preflight contract. Adam PR190 merged as
`67378ddafc031a61319e2b33571e6ebd49edafc7`, implementing Google PKCE, server-side
sessions, CSRF checks, and Eve conversation ownership. PR191 then combined the
browser chat UI with repairs to the 0.1.1 release snapshots. All nine exact-head
CI jobs passed: the workspace suite, PostgreSQL suite, lint gate, and six SQLite
end-to-end shards. PR191 merged normally as
`639c781d9a82bfe26f87add12a170f044a9e6fd7`; its tree exactly matches tested head
`1b04c661557302b377e52b56dc9a9b39a2fc6222`.

Andrew selected `adam.horde.sh` as the initial public Adam hostname, with origin
`https://adam.horde.sh` and OAuth callback `https://adam.horde.sh/auth/callback`.
The corrected Google web-client credentials are now stored and readback-verified
in `projects/697923010092/secrets/adam-google-oauth-client/versions/1`. The payload
has `client_id` and `client_secret`; never print these values or commit them.
The DNS A record resolves to reserved global IP `34.120.5.209` (`adam-public`,
project `horde-fleet`). Use the
[network-only certificate bootstrap](identity-and-transport.md#prepare-dns-and-https-before-application-installation)
to provision the edge independently of product credentials. The live edge was
created from merged system PR25 and verified on 2026-09-27 UTC: ingress uses
the reserved IP, the managed certificate is active, and normal hostname/chain
validation passed. HTTPS returns 502 because the closed Service has zero
application endpoints. A repeat preparation created zero resources. See the
[live receipt](identity-and-transport.md#live-edge-receipt-2026-09-27-utc).
Application readiness still needs live checks. No public login has been
deployed. Live browser login and an authenticated Run preview gateway remain gates.
The browser chat integration reuses `adam-web`. Its real WASM build, 20 native
checks, 11 mocked Chromium checks, native-host smoke, and independent review
passed before integration.
Compile-only Cloud Build `32285328-46f2-4bcf-be0d-ba6e817f265b` also passed from
the tested source, including the embedded browser bundle and compiled host
routes. It published no image. Final Cloud Build
`6f571780-32e4-40e8-a536-4ff005f9bbe6` then published both Adam images from the
merged commit. The installer pins their exact digests; see the
[image receipt](identity-and-transport.md#adam-container-publication-2026-09-27-utc).
[CLI 0.1.1](https://github.com/gethamster/adam/releases/tag/v0.1.1) is also
published from that exact commit. All four platform archives and both checksum
forms were downloaded and verified; the native Darwin CLI reports `0.1.1`.

Signals 0.1.3 has been published from
`8c79706c7d882a033bda7a8a45984c18ce8d8324` and verified by exact-digest Docker
health, project-scope denial, replay, and conflict checks. Its system image pin
now includes dedicated finding-only service grants. Provision each caller's
grant and private credential before integration; no worker credentials or
permanent Signals deployment were installed. See [the receipt](observability.md#signals-finding-credentials-2026-09-26).

A private `clickstack-canary` Helm release is running in
`hamster-observability` with HyperDX 2.39.1 and MongoDB 8.0.32. The operator MCP
canary passed authentication, scoped query, second-tenant row exclusion, unknown
source denial, and key rotation. See the [receipt](observability.md) and
[chart instructions](../signals/charts/clickstack/README.md). No worker grants exist.
Finish second-team valid-source denial, enforced tool restrictions, private TLS,
and hardened Adam/Horde worker client checks before expanding access. The existing
ClickHouse policy has an additional narrow `clickhouse-clickstack-canary`
ingress rule; do not broaden or remove the original Signals rule.

The official Go SDK v1.3.1 operator probe also passed on 2026-09-27 UTC, including
protocol negotiation and POST/SSE consumption. See its
[receipt](observability.md#go-mcp-client-probe-2026-09-27-utc). It does not prove
Adam/Horde client access or server permissions. Source inspection supports a
[curated Signals-owned adapter proposal](identity-and-transport.md#clickstack-worker-boundary-proposal),
with a project-specific ClickStack configuration domain for the initial worker
connection. No adapter or worker grant has been deployed.

Adam's actual `McpConnectionClient` also passed a trusted loopback operator probe
at source `861299e589284ed5bc7ce620a8a3469833e42b47`, using its default Auto
lifecycle. It discovered one filtered search tool and verified one observation's
ID, tenant, and project. See the
[receipt](observability.md#adam-mcp-client-probe-2026-09-27-utc). Temporary credentials
and the port-forward were removed. Server permissions, HTTPS, client redirect
and response bounds, and Horde executor compatibility remain unverified.

## First actions on resume

1. Read this file, [readiness](readiness.md), the five repository instructions,
   and the current PRs. Fetch `origin/main` in every checkout. Preserve other
   agents' work. For new local macOS tasks, use independent sandbox checkouts on
   the development volume as described in [AGENTS.md](../AGENTS.md).
2. Recheck the live cluster with the exact context and project above. Confirm
   ClickHouse 1/1, the private Horde canary 4/4, and fresh `ax-5` readiness.
   Adam and Runs are deployed as described below; Releases, Signals, and WALGIT
   still need their product deployments.
3. Continue the Horde subscription/cache canaries and WALGIT policy setup in
   parallel. Have Adam and Releases agents agree on the versioned checkpoint,
   acceptance, and preview identity contracts. Keep a list of missing OIDC and
   tenant target identifiers for Andrew.
4. After changing `system`, run `./scripts/check.sh`, inspect the diff, ship a
   PR, merge after checks, and verify the deployed state. Re-run only the live
   canaries affected by the change. Do not claim a full release from a green
   Helm rollout.

## Prompt for a new Codex task

Open `/Users/andrew/code/system/docs/handoff.md` and continue the GCP-only
five-repository branch-based Runs installation. Verify the current repository
heads and live cluster state before acting; treat the document's timestamp as
a snapshot. Work through its dependency-ordered queue, starting with Horde
subscription/disk gates and WALGIT branch policy. Coordinate versioned interfaces
with the Adam and Releases agents. Use only the Google Cloud CLI, keep secrets
out of Git, skip AWS, HA, and recovery work, and ship tested changes through
the repositories' PR, merge, and established release workflows. Report exact
remaining external inputs rather than marking an unproven canary complete.

## Adam deployment receipt, 2026-09-27 UTC

Adam 0.1.1 and Runs are running as `adam-0` in `hamster-system`, on the
`system-workloads` node pool. Both containers are ready with zero restarts at
this snapshot. The resolved image digests match the published pins from
Adam merge `639c781d9a82bfe26f87add12a170f044a9e6fd7`. The actual Pod owner,
StatefulSet generation/revision, Secret references, UID 10001, disabled service
account token, mounts, and two 20 GiB PVCs were checked before attachment.

The initial invitation is the verified Google subject for
`andrew@tryhamster.com`, scoped to tenant `tryhamster`, project `adam`, with
reader, contributor, and operator roles. It grants no release, approval, or
routine-fix authority. Google signature, issuer, expiry, verified email, and
CLI audience were checked to establish the stable subject; that CLI token is
not accepted by Adam's separate web-client audience.

Credentials were loaded privately from pinned Secret Manager versions:
`adam-google-oauth-client/versions/1`, `adam-runtime-auth/versions/1`, and
`adam-anthropic-api-key/versions/1`, in project `horde-fleet`. Separate
`adam-conversation-env` and `adam-runs-env` Kubernetes Secrets were created and
readback-verified without displaying their values. Only the conversation
container receives the model key; only Runs receives the Google client secret.
The model metadata API returned 200 for `claude-sonnet-5` with this key; that
check does not prove a completed conversation.

Private probes and the public HTTPS probes at `https://adam.horde.sh` passed:
sign-in shell 200, anonymous session and Eve info 401, malformed session 401,
unauthenticated logout 401, invalid OAuth callback 401, exact Google PKCE/nonce
redirect, and rejection of a real Google CLI-audience token with 401. Public
TLS used normal trust and hostname verification. The public Service was
attached using an expected resource version and closed-selector check. Adam's
explicit `BackendConfig/adam-health` uses HTTP port 3000 and path `/`, with a
3600-second backend timeout for chat streams; without
it, the initially empty backend left the controller firewall permitting only
8080 and the public edge returned 502. The controller reconciled its firewall
after the health configuration, and the public root returned 200.

A real invited browser login, model reply, CSRF/logout, conversation isolation,
and project-scope checks are still pending. `full_conversation_host_ready`
remains false. This independent deployment has no Horde/Releases downstream
credentials and no Runs Service; it cannot yet execute or promote a complete
branch-based Run. Existing AX-owned network policy still permits Signals pods
to reach Runs port 8080, but this installation grants no Signals token.

Safe local receipts are in
`/var/folders/62/mqlh748s4cjb702v4vn2g4300000gn/T/adam-deploy-47b51ab6/`:
`deployment-receipt.json`, `private-receipt.json`, and `public-receipt.json`.
Private environment files in that directory are not handoff artifacts and must
not be copied into Git. Follow [the deployment instructions](adam.md) to resume.

## Browser verification and the chat repair

The public installation currently runs Adam 0.1.3 from
`c4fe4c9102b0a7b07612aacf822534e9a5f90683`. GCP build
`db56b9f7-030a-4a1f-bbc5-42c5929a7afb` succeeded; source labels, image smoke
tests, StatefulSet/pod identity, retained PVCs, and public HTTP probes passed.
The two Adam pins in `distribution/images.lock.example.json` match those live digests.
StatefulSet revision `adam-8ff89fc5` has two ready containers with no restarts.
An initial rollout timeout cleared after the retained RWO disks attached to
its new node. The safe deployment receipt is `deployment-0.1.3-receipt.json`
in the private deployment directory listed above.

Actual invited-user Safari testing exposed defects that HTTP probes missed:

- Adam PR 196 repairs an anonymous 401 incorrectly showing a session-check
  outage. Sign-out, signed-out reload showing Google sign-in, and normal Google
  login returning to the composer now pass on the live 0.1.2 installation.
  No cookies or tokens were extracted. `browser-auth-0.1.2-receipt.json`
  records these results.
- Adam PR 197 selects the direct Anthropic model helper instead of gateway
  routing and sends Sonnet 5 adaptive thinking. Its previous request failed
  on `gateway.exa_search`; a wire canary also reproduced the unsupported
  manual-thinking format. The native-search and adaptive-thinking wire
  canaries passed, but neither included owner metadata.
- A fresh signed-in 0.1.2 chat fails with
  `metadata.userId: Extra inputs are not permitted`. Adam PR 198 translates
  this field to `metadata.user_id`, validates its supported schema without
  echoing values, and preserves an authored native identifier. A bounded
  live request with corrected metadata, adaptive thinking, medium effort,
  and native search returned HTTP 200 and the exact controlled reply
  `ADAM_METADATA_OK`. `provider-metadata-receipt.json` records that narrower
  check; it does not substitute for a chat through Adam.
- PR 198 also removes the example's one-hour absolute conversation lifetime.
  New conversations use the framework's 30-day default. Failed/expired
  conversations retain their history and terminal status; start a new chat
  for the repaired configuration. No failed workflow is reopened.

[PR 198](https://github.com/gethamster/adam/pull/198) merged normally after
all nine checks passed in run `36303247817`. Accepted source
`c4fe4c9102b0a7b07612aacf822534e9a5f90683` has exactly the tested
`fa45de46bec15393922d521e94732f1654e4e2a7` tree. The 65-crate version
gate passed for 0.1.3. [The CLI release](https://github.com/gethamster/adam/releases/tag/v0.1.3)
published successfully in run `36308169147`. All four platform archives,
their individual checksums, and aggregate `SHA256SUMS` were verified; the
native Darwin ARM CLI reports `0.1.3`. Both GCP images were subsequently
published and deployed from that same accepted source.

Andrew restored Google Cloud CLI authentication. Never launch authentication
or use Cloud Console. The 0.1.3 browser canary no longer reports the provider
request errors, but the assistant bubble remains empty. A separate bounded
CLI invocation inside the deployed Adam container, with a fresh temporary
database, received the exact controlled response `ADAM_STREAM_OK` in its
`message.completed` event. This proves the deployed backend/model path;
it does not prove browser rendering.

The browser keyed list creates a message row at `step.started` and captures
plain message data. Later chunks with the same message ID do not refresh that
row. A 0.1.4 repair is in progress with a regression that waits for the empty
row before sending separate delayed text chunks. Keep message and input-form
identity stable while making their content reactive. After testing, normal
merge, and publication, deploy the reviewed digests and follow the complete
conversation checklist in [adam.md](adam.md). Preserve earlier failed
conversations and their history.

`full_conversation_host_ready` remains false. Chat replies, isolation and
project scopes, and the complete Horde/preview/Releases path are not yet
verified on this installation. Runtime environment files in the private
receipt directory contain secrets and must never be copied into Git.

The 0.1.3 publication receipt and staged build inputs are in
`/var/folders/62/mqlh748s4cjb702v4vn2g4300000gn/T/adam-013-release-idoteg31/`:
`receipt.json`, `source/`, and `cloudbuild.json`. The source is an exact Git
archive of the accepted commit. Build
`db56b9f7-030a-4a1f-bbc5-42c5929a7afb` has already completed. Do not resubmit it or overwrite the published version. Check the receipt before
retrying any uncertain submission or publication. Use a new version and its
exact accepted source for the browser repair.


## Native artifact builds and promotion

Deployment must consume an existing image digest. The installer already does
so; it never invokes an image build. Adam CI currently produces test binaries
and sandbox infrastructure, rather than deployable Adam and Runs images.
Artifact production and validation therefore remain an explicit earlier
stage. Preview, deployment, and release must reuse those outputs without
compiling or creating another image.

[Adam PR 201](https://github.com/gethamster/adam/pull/201) contains the reactive
chat repair, 0.1.4 version inputs, and Dockerfiles that reuse tooling and one
native compilation for both runtime images. The tested head was
`550a2523fbca07a1509ddb8a22ba05ce1aa15895`. All 15 production-WASM browser tests,
13 native web tests, native/WASM scoped clippy, formatting, independent review,
and the 65-crate version gate passed. Full CI run `36331945380` passed all
nine checks. PR 201 merged normally to
`9ac1de8e26e7382b63f0b612677e109f3a3df5b0`; its Git tree matches the tested
head exactly. Production artifact creation from this accepted source is a
separate stage; deployment consumes the resulting existing digests.

The optional [native builder](releases.md#manual-native-adam-image-builds) runs
on the existing private `horde-build` cluster. It has a separate
`adam-publisher/adam-image-builder` identity with only a repository-scoped GAR
writer grant; ARC identities are unchanged. A disposable 200 GiB PVC preserves
Docker/BuildKit and Cargo caches, with pruning to 120 GB and a 40 GiB admission
reserve. Job submission, diagnostics, and stop uncertainty have private
receipts; uncertain stops retain the publisher lock. Artifact reuse checks
read manifest/config metadata without starting a Job or downloading layers.

The first cache-only Job, `adam-image-build-e75b82825cb1`, caught a compiler
mismatch: the image installed the WASM target for Rust 1.98.1, then the
repository selected stable after copying source. It published no image.
The Dockerfiles now pin the observed Rust image digest and compiler selection.
Revised-source Job `adam-image-build-c4494edf264b` passed on the reviewed
PR head. With tooling already cached and Rust targets warming, compilation
took 527 seconds and total job time was 585 seconds. A separate second Job,
`adam-image-build-32e62d5ef33f`, reused the persistent cache across pods:
compilation took 3 seconds and total job time was 57 seconds. Both the WASM
and native compilation layers were cached, and both final image targets shared
the native output. These are cache-only measurements; neither Job published
an image or made provider requests. Both Jobs, their pods, and their locks
were verified absent afterward; the cache PVC remains.
Its private receipts are under
`/var/folders/62/mqlh748s4cjb702v4vn2g4300000gn/T/adam-native-acceptance-jrz7tfvl/`.
A fully cold build was not measured: the failed first attempt had already
cached tooling. A private checkpoint with one UI text edit rebuilt the browser
bundle in 32.77 seconds. Combined image solves took 314 seconds (378 seconds total).
Tooling and third-party dependencies remained cached, but native workspace
crates rebuilt. This is the measured edit time; the 3-second unchanged-source
solve does not represent iteration speed. All three successful Jobs, pods, and
locks were removed. Runtime image checks remain pending. Do not claim a working
deployed browser chat until the production browser check passes.

The standalone reuse check also passed against the existing 0.1.3 images.
Registry manifest/config reads verified both digests and source labels in about
5 seconds. Publisher Job counts stayed at zero and the local image set did not
change. The input records that it derives from the earlier verified Cloud Build
publication, rather than claiming a native build. The private result is
`reuse-existing-verified.json` beside the acceptance receipts.

The first 0.1.4 production export held on a Docker-driver BuildKit conflict
between `rewrite-timestamp` and unpacking. Registry reconciliation found no
accepted-source image tags, and the failed Job, pods, and lock were removed.
The exporter fix removes that optional timestamp rewrite while retaining
commit-derived `SOURCE_DATE_EPOCH`, source labels, and provenance. Exact digests
identify reviewed artifacts; byte-identical rebuilt layers are not claimed.

## Adam 0.1.4 publication and digest-only rollout (2026-09-27)

[Adam PR 201](https://github.com/gethamster/adam/pull/201) passed all nine checks
on `550a2523fbca07a1509ddb8a22ba05ce1aa15895` and merged to
`9ac1de8e26e7382b63f0b612677e109f3a3df5b0`. The accepted and tested Git trees
match. [The 0.1.4 release](https://github.com/gethamster/adam/releases/tag/v0.1.4)
passed workflow `36334131101`; all four platform archives, their checksums,
and the combined checksum manifest were verified. The native Darwin ARM CLI
reports version 0.1.4.

The separate native artifact stage produced both OCI indexes from that accepted
commit. After the exporter repair, cached production/export took 8 seconds and
total Job time was 65 seconds. Independent manifest/config-only reuse confirmed
the exact top digests, unique Linux AMD64 children, and source labels without
another build or layer download. Runtime smoke checks passed health, root and
session shells, JS/WASM MIME and WASM magic, missing assets, and anonymous
access denial without provider calls. System PRs
[29](https://github.com/gethamster/system/pull/29),
[30](https://github.com/gethamster/system/pull/30), and
[31](https://github.com/gethamster/system/pull/31) merged after checks and bounded
independent reviews; tested tree equality was verified for each.

The rollout consumed those existing digests with a resource-version and old-image
comparison before changing only the two StatefulSet image references. It invoked
no builder. The live spec differs only in those image fields; Service, PVCs,
Secret references, account grants, and runtime settings were preserved. Both
containers report ready with zero restarts at revision `adam-5d77d5c8cc`,
generation 4. Public anonymous/malformed-session denial, invalid callback and
logout, Google PKCE redirect, and wrong-audience Google token denial passed.

Safari initially received gateway errors while CLI probes succeeded. Read-only
load-balancer diagnostics later confirmed HTTP/3 backend 200 responses, with the
NEG, ready Kubernetes endpoint, and health check agreeing. No routing, TLS, QUIC,
or authorization change was made. Edge propagation is a plausible explanation,
rather than a proven root cause.

A fresh normal Safari sign-in returned to Adam and a controlled chat was submitted
at `/s/wrun_01M3HX6RT0SV7ZTZNS9Z2YES6Y`, asking for `ADAM_014_OK` without tools.
Foreground-window changes initially interrupted observation. Once the user
held the test tab foreground, its `ADAM_014_OK` reply was visible. Reload
preserved history; a new prompt recalled that token without including it.
Normal sign-out and signed-out reload passed, Google sign-in returned to Adam,
and a new message received `ADAM_SIGNIN_OK`. The user's other conversation was
preserved. The separate Codex browser Google passkey attempt was abandoned at
the user's request to use Safari. No credentials or cookies were copied
between browsers.

The complete publication receipt and metadata/runtime evidence are under
`/var/folders/62/mqlh748s4cjb702v4vn2g4300000gn/T/adam-014-release-1jdelx8g/`.
The live identity receipt is `deployment-0.1.4-receipt.json` under the existing
private deployment directory. This verifies a scoped Adam rollout, not the full
Thread/Run/preview/promotion system. Whole-system readiness remains false.


## Module names and transport agreement (2026-09-27)

Andrew approved Discovery (Adam), Delivery (Horde), Releases, and Signals.
The module map in the README defines responsibility; existing repository names,
API paths, image references, environment variables, Kubernetes identifiers, and
`adam.horde.sh` remain unchanged. HTTP contracts come first, with MCP as the
agent-facing adapter. Discovery hosts most agent interaction; each service
remains independently operable and owns its data and authorization. See
[identity and transport](identity-and-transport.md) for the agreed conventions
and remaining HTTPS, grant, error, tracing, and operation-status work.

Signals should include a separate operator-owned system telemetry scope for
runtime diagnosis. Use an explicit tenant/project grant as the initial logical
namespace, with separate producer and operator credentials. This is planned,
not deployed; the ClickStack operator canary does not establish system-wide
collection or agent access.

A read-only source audit found that Discovery chat exposes Run lookup but no
human submission tool. The public Run PUT registers existing Delivery work;
the Signals action-intent endpoint is a separate authorized submission path.
The next integration adds user-authorized submission with server-side repository
selection and idempotency, rather than sharing Signals credentials. The scoped
pair helper currently rejects downstream settings and also needs a reviewed
extension. Preserve the running conversation deployment during this work.


## Running end-to-end plan (2026-09-27)

This section is the continuation record for the current implementation. Update
it at each reviewed commit, merge, publication, and live acceptance result.
Andrew requested concurrent work and expects to switch Codex accounts soon.
Account changes do not change GCP or GitHub credentials. Do not restart builds
or publish versions until their recorded remote state has been reconciled.

### Current milestone

Connect an invited Discovery conversation to one authorized Delivery Run, then
verify branch iteration, preview, accepted-digest promotion, and a Signals
finding linked back to its Thread. Deployment consumes an existing artifact;
it must not trigger a build. GCP only; no AWS, HA, or recovery work.

### Parallel implementation tracks

| Track | Owner task | Isolated checkout and branch | Acceptance and status |
| --- | --- | --- | --- |
| Discovery submission | `discovery_run_submission` | `/Users/andrew/code/adam-run-submission`, `codex/user-run-submission` | In progress from Adam `9ac1de8e26e7382b63f0b612677e109f3a3df5b0`. Add contributor/operator submission, approved server-side repository, Thread/Brief identity, durable retry and conflict tests, and chat tool. No live grant or rollout yet. |
| Delivery HTTP contract | `delivery_http_contract` | `/Users/andrew/code/system-delivery-http`, `codex/delivery-http-contract` | In progress from System `cee5faaf1a92411f03e8ae37ca8c72fdf7450fc4`. Add structured bridge errors and bounded request/trace identity; preserve success payloads and project binding. Mutations with unknown outcomes require reconciliation. No live rollout yet. |
| Signals producers | `signals_system_scope` | `/Users/andrew/code/signals-system-scope`, `codex/system-observation-grants` | In progress from Signals `8c79706c7d882a033bda7a8a45984c18ce8d8324`. Add project-scoped observation-write grants and prove denial, retry, and ClickHouse outage behavior. No live producer credential or deployment yet. |
| Composition and handoff | Root | `/Users/andrew/code/system-adam-session-401`, `codex/end-to-end-running-plan` | Own the running plan, helper integration, pinned image receipts, live installation, and final acceptance. Coordinate exact configuration and contracts before changing the existing Discovery pod. |

Workers own their listed repositories/files and must preserve others' changes.
Their first stopping point is a tested commit and attached PR for coordinated
review; root continues normal merge, established publication, and verification.
Do not treat a worker's final report as a deployment receipt. New agent task
names may be unavailable after switching accounts; use the checkout, Git branch,
PR, and test record as the durable continuation handles.

### Ordered remaining gates

1. Review the three changes together. Verify permission boundaries, durable
   idempotency, structured errors, unknown-outcome handling, and no credentials
   in model-visible arguments or logs. Run required repository checks and merge
   only tested heads under normal protections.
2. Publish new product versions from accepted commits through their established
   release paths. Build and validate images on the existing native infrastructure,
   pin their exact source/digests, and verify reuse without starting a build.
   The local machine has about 15 GiB free; avoid local image pulls or full
   workspace builds. Preserve existing remote build caches and publisher locks.
3. Extend scoped Discovery installation to support validated downstream
   configuration, approved project repositories, and independent grants. Align
   deployed module HTTPS, scoped service identities, request correlation, and
   structured errors. Keep Google browser identity distinct from service tokens.
4. Register an isolated source repository with Delivery, provision explicit
   Discovery-to-Delivery grants, and verify an invited user's Run submission,
   project/repository denial, identical retry after lost response, changed-body
   conflict, and the exact authoritative branch/head. Keep historical chats.
5. Deploy permanent Signals with dedicated operator system scope, separate
   producer grants, and ClickHouse configuration. Prove system observation
   ingestion and operator query, tenant denial, bounded failure when Signals or
   ClickHouse is unavailable, and local health/log access during an outage.
   ClickStack agent access still needs server-side restrictions and HTTPS.
6. Complete WALGIT identity/ref protection and external Git source acceptance.
   Validate direct authorized fast-forwards, conflict and force-push denial,
   stale feedback, repeated checkpoints, and preservation after preview failure.
7. Wire verified checkpoint artifacts to stable project-authorized previews.
   Deploy Releases with target-scoped IAM. Promote the reviewed digest only;
   hold on changed Run or main heads, reconcile lost responses, check health,
   and close the Run only after verified release.
8. Complete shared subscription grants/budgets/reservations, worker loss,
   uncertain outcomes, and critical disk-pressure suspension. Warning-pressure
   admission, 30 GiB cache cleanup, and resumption already have live receipts;
   they do not satisfy the remaining fleet gates.
9. Prove a Signals finding linked to the same Thread can create authorized
   routine maintenance work, with policy denial for unsupported work and no
   release authority granted by telemetry. Record full-path receipts for both
   WALGIT and external Git before marking whole-system readiness.

### Last live check

On 2026-09-27, CLI credentials were active for `andrew@tryhamster.com` in the
explicit `horde-fleet` project. In
`gke_horde-fleet_us-central1-a_horde-workers`, `hamster-system/adam` and
`hamster-system/horde` each had one ready replica out of one desired. These
read-only checks prove current workload readiness, not the new integration.
Discovery 0.1.4 and its prior browser receipts remain the deployed baseline.


### Parallel checkpoint update

The HTTP failure schema and running plan merged as
[System PR 34](https://github.com/gethamster/system/pull/34), accepted source
`199fdbb5a428c146e103b274d6317bd9c812963b`. All 18 schemas have representative
messages; malformed and unknown-outcome retry cases are rejected. Required
System checks passed and accepted/tested trees matched.

[Signals PR 9](https://github.com/gethamster/signals/pull/9) passed CI
`36337898340`, local vet/race/build/publisher mocks, and independent authorization
review. It merged as `a6a852e57fb7ee9ded27e91ffa56432011a839d1`; accepted and tested
trees matched. It prepares version 0.1.4 and supports scoped observation writers.
**Publication and deployment have not happened.** The established publisher
builds through Docker; use the native cluster before publication rather than
pulling/building images on this disk-constrained machine. Registry inspection
found 0.1.1, 0.1.2, and 0.1.3 only before merge; recheck before publication.

[System PR 35](https://github.com/gethamster/system/pull/35) contains Delivery
bridge errors, request IDs, validated trace context, and safe correlation logs.
Tested head `8829e715b99d0a0f1bdd9c2c11bafc89468b33e8` passed bridge race/vet with
81.9% coverage and full System checks. Independent review found no material
issues. No bridge image publication or live rollout has happened. Trace context
currently reaches the adapter execution context, not Horde's Unix protocol.

The root is extending the scoped pair installer on
`codex/discovery-delivery-config` to validate the complete optional Delivery
settings, approved repository paths, and existing human project grants. It
requires the owned private HTTPS origin. TLS listener/trust-chain provisioning
and the new accepted Discovery image pins remain explicit pre-rollout gates.
Root helper tests demonstrated RED before the change, then all 14 helper tests
passed. Independent review found malformed token and repository validation
issues; both were repaired and the reviewer reran all 14 tests successfully.
An executable source capability allowlist is empty until a capable image is
published and verified, so the current 0.1.4 image cannot enable submission. This is configuration validation, not a live integration receipt.


Discovery submission is in
[Adam PR 202](https://github.com/gethamster/adam/pull/202), checkout
`/Users/andrew/code/adam-run-submission`, branch `codex/user-run-submission`.
Initial tested head `983d85355109e55dbca40621587437ecf2c6ebc0` passed 37 Runs
tests, focused clippy, formatting, and the 65-crate 0.1.5 version gate. Full CI
`36338113521` was queued at inspection. Independent review found misleading
retry guidance for Releases errors; the worker is repairing that issue. Fetch
and inspect the latest PR head and its CI before merge. No 0.1.5 tag or image
has been published and no live Discovery rollout has happened.

The build cluster has running dedicated Adam x64 runner pods. Use those runners
for validation/publication and preserve unrelated active jobs. Do not interpret
queued GitHub jobs as proof of a runner outage or cancel other work. The native
publisher cache is separate from ARC; acquire its lock before any image build.


### Latest continuation checkpoint

System PR 35 merged as `436e0bd38a84bfc2c6dc45c2480e58bab64a94eb`. System
[PR 36](https://github.com/gethamster/system/pull/36) merged as
`107851ed72cb906024970b84b2e41fba33b6ceee`, with accepted/tested tree equality.
The scoped configuration gate now requires a source in
`RUN_SUBMISSION_SOURCES`; that allowlist is intentionally empty. Do not add a
source until its submission implementation and published image identity pass
validation. All 87 Python tests and remaining System checks passed. No live
configuration was enabled.

Adam PR 202 advanced to `e847d07a0880fa372454950ef8607005123ecf41` after the
review repair. Releases errors now return `retryable=false`. The new HTTP
regression covers a held release, a committed promotion with a lost response,
and subsequent same-key reconciliation without another write. All 39 Runs
tests, focused clippy, formatting, and diff checks passed; independent fix review
found no remaining material issue. **Wait for every required CI job on this
exact head or a later reviewed head before merging.** Do not merge based on
results for `983d853` or publish 0.1.5 before accepted-source verification.

A fourth bounded track, `signals_system_scope`, is now preparing a native
service artifact publisher in `/Users/andrew/code/system-service-publisher`,
branch `codex/native-service-artifacts`. It owns a new service publisher script
and tests plus its section in `docs/releases.md`; root owns this handoff.
It must reuse the existing private native builder infrastructure and serialized
cache/lock safeguards, with fixed Signals and bridge build profiles. It must
not change IAM, build on Cloud Build, download local image layers, add a GitHub
trigger, or deploy. Live publication waits for reviewed tests and accepted source.
If safe lifecycle reuse requires a broad refactor, report that limitation and
keep the work bounded instead of copying unreviewed orchestration.

Next operator actions are to inspect Adam PR 202's exact-head CI, complete normal
merge and established 0.1.5 CLI release, review the native service publisher,
then publish/verify Signals, bridge, and Discovery image identities. Provision
private bridge TLS and explicit client trust before enabling the optional
Discovery integration. The running installation remains Discovery 0.1.4 plus
its earlier Delivery/AX canary and private ClickStack/ClickHouse.


### Native publication in progress

System native service publisher PR 38 merged as
`fb675711f026f0ca12b6387bfe80e5961a42c060`. It integrated the latest handoff
before final checks; reviewed code files were unchanged and accepted/tested
trees matched. Final System checks passed 99 Python tests and the usual Go,
Helm, OpenTofu, and 18-schema gates. Independent review reran all 12 publisher
tests and found no material issue.

The Signals publication uses accepted source
`a6a852e57fb7ee9ded27e91ffa56432011a839d1` and immutable tag `signals:0.1.4`.
The prospective Job was rendered and reviewed, and the existing registry's
immutable-tag policy verified. Submitted Job is `adam-image-build-3cc8a648b231`
in `adam-publisher`, context `gke_horde-fleet_us-central1-a_horde-build`.
Private receipts, submission, rendered Job, and log are in
`/var/folders/62/mqlh748s4cjb702v4vn2g4300000gn/T/native-service-release-nbp7e64c/`.
At this checkpoint the log showed a pushed manifest; completion, source/digest
verification, runtime validation, and cleanup were still being checked. This is
not a rollout or a whole-system acceptance result.

If interrupted, inspect `signals.json`, its submission and diagnostics, the
exact Job and pods, `adam-image-builder-lock`, and GAR tag identity before any
retry. Do not delete another owner's lock, reuse the cache with a live pod, or
start a second publication because a response was lost. A retained lock means
stop was not confirmed. Use the service publisher's metadata-only receipt reuse
after artifact identity is established. The bridge publication is not yet
submitted at this checkpoint. Discovery PR 202 exact-head CI is
`36338325807`; the earlier run was superseded, not a current-head pass.


### Native publication verified

Signals and bridge publication completed successfully from their fixed accepted
sources. Signals digest is
`sha256:2ee32c00f62ab821ef7c8e10a190148d0d36875b12b8e2a33ac0ce309729a4af`;
bridge digest is
`sha256:6fae0c63bb856400ed19904cc6616b4d1979df0d01c0b191356f924e8be3956a`.
Both source/platform/digest identities and Signals version/bridge Horde base
labels passed. Each compile/export took 29 seconds; total Jobs took 46.43 and
47.52 seconds respectively. The owned Jobs, pods, and lock were confirmed absent.
Cache PVC remains. Separate metadata-only reuse passed for both with no build.

The published Signals image passed a temporary GKE scope canary against the
existing ClickHouse: scoped producer write, operator readback, stable replay,
changed-body conflict, and tenant/project/operation denials. The new bridge image
passed matching Horde CLI, shared daemon health, structured denial/correlation,
project rejection, and a read-only known task summary. The bridge canary mounted
Delivery's existing data PVC read-only on its node and used a label excluded from
the live Horde Service selector. The original pod UID/readiness were preserved.
Both canary pods and their temporary Secrets were confirmed removed.

Final build, metadata reuse, runtime, and cleanup receipts are in the private
`native-service-release-nbp7e64c` directory recorded above. These observations
supersede the publication-in-progress state. No permanent Signals credentials,
module HTTPS, telemetry collectors, or live bridge rollout have been added.
The lock update consumes existing digests and starts no build or deployment.

### Run module and PostgreSQL direction

Andrew named AX/Agent Substrate execution the Run module and prefers most
durable SQLite state in PostgreSQL, with local execution exceptions where they
make sense. The system now describes five modules: Discovery, Delivery, Run,
Releases, and Signals. A branch-based Run remains a unit of work and may use
several sandboxes; the Run module provides execution.

One PostgreSQL server may host separately owned databases/logins. Discovery's
conversation/workflow and Runs stores need separate databases because their
table names overlap. Shared infrastructure does not permit cross-module SQL
or change authorization. Redis needs consumer prefixes and restricted commands;
ClickStack retains MongoDB and observations remain in ClickHouse. No datastore
or live credentials were changed for this decision.

The deployed services and installer remain SQLite-based. Discovery's workflow
already supports PostgreSQL; Runs and browser sessions do not yet. Delivery's
public `Store.conn` and SQLite transaction/migration calls couple persistence
to scheduling and coordination, so it needs a service-owned storage change,
not a connection-string replacement. Releases uses rusqlite; Signals uses
database/sql with the SQLite driver. Follow the detailed
[storage direction](identity-and-transport.md#storage-direction) and retain
current functional deployments until each backend passes real PostgreSQL
concurrency, idempotency, and ownership checks. HA and storage recovery remain
outside scope. Repositories and sandbox/cache disks remain filesystem storage.

System PR 39 merged at `9e9a1b2df204f3d976d613aa40919b5ce3208d94` and its tree
matches tested head `caa2fa2970baad4829ac914803fc818783fd30ba`. Signals and bridge
artifacts are published and pinned; no permanent rollout occurred. Discovery
PR 202 passed all nine checks on `e847d07a0880fa372454950ef8607005123ecf41`
in run `36338325807`, then merged normally at
`6137dabfa7b8807ee3c0c095353704c2dc75b8b7`; the accepted and tested trees match.
The accepted source declares 0.1.5. Its CLI release and native image publication
are the next stages, not completed rollout evidence.

Read-only migration assessments found the following implementation boundaries:

- Discovery conversation/workflow can select its existing PostgreSQL backend
  with `ADAM_POSTGRES_URL`; live SQLite history does not migrate automatically.
  Runs and browser auth need PostgreSQL implementations, explicit ordering,
  per-Run concurrency control, and atomic one-time OAuth state consumption.
- Signals' database/sql store is a small first port. Replace implicit rowid
  ordering and select-before-insert reservations with explicit sequences and
  conflict-safe transactions. Keep one dispatcher until durable work claims
  are implemented. ClickHouse observations remain separate.
- Releases' store has inline SQLite migrations and immediate transactions.
  Preserve release/event atomicity and serialize external promotion per release.
  A process mutex does not protect promotion across multiple processes.
- Delivery's direct rusqlite coupling spans scheduling and ownership. Define a
  persistence boundary before porting transactions; preserve uncertain account
  reservations, exclusive claims, and branch integration semantics.

Implement the backend changes in their own repositories and publish verified
images before changing installer connection settings. Existing SQLite support
may remain an explicit local option; a PostgreSQL startup failure must not
silently fall back to an unrelated SQLite database.

### Discovery 0.1.5 publication started

System PR 40 merged at `4e71127dac37607c593eaa5eec320a0965985bfb`, with the
same tree as reviewed head `b8a2b6e48de0cf2f87beea7e145d72b25c2083d2`.
This records PostgreSQL migration intent and the Run module; live backends
remain unchanged.

Discovery's accepted `6137dabfa7b8807ee3c0c095353704c2dc75b8b7` was tagged
`v0.1.5` through its established CLI release process. Workflow `36340237519`
is the publication handle; assets, checksums, and binary version still need
verification. Do not retag or restart publication after an uncertain response.

The same exact accepted source was submitted to native build Job
`adam-image-build-60487fbc857a` in `adam-publisher`, context
`gke_horde-fleet_us-central1-a_horde-build`. The rendered Job was checked against
the existing dedicated publisher identity, persistent cache, Docker sidecar,
and resource bounds. No other publisher Job or lock existed at submission.
Private receipt, submission, and log directory is
`/var/folders/62/mqlh748s4cjb702v4vn2g4300000gn/T/adam-0.1.5-native-h45g_orj/`.

If interrupted, reconcile the exact Job, its pods, `adam-image-builder-lock`,
the two immutable Git-SHA tags, and `build.json` before any retry. Retain an
uncertain lock. Confirm source/digest/platform identity, runtime checks, and
owned Job/pod cleanup before updating pins. These are publication stages;
the live Discovery 0.1.4 deployment, current downstream capability gate, and
whole-system readiness remain unchanged. Deployment must consume existing
artifacts and must not build.

### Storage choices require a reason

Andrew clarified that natural SQLite use is acceptable. The goal is fewer
moving parts, with a reason for each datastore choice. This supersedes the
blanket PostgreSQL direction in PR 40 and the earlier migration checkpoint.
No backend port, database import, live credential change, or datastore rollout
has started. Read-only migration assessments remain useful if a port is chosen.

SQLite is embedded in the service, so moving it to an already-required
PostgreSQL server can reduce database-specific volumes but adds configuration,
credentials, network dependence, and concurrency work. Preserve natural
SQLite in the single-controller Delivery and small Releases/Signals stores
initially. Evaluate Discovery's existing PostgreSQL workflow backend first,
without assuming Runs/browser stores must follow. Run retains supported
AX/Substrate dependencies and useful local state. Sharing infrastructure still
requires separate owned databases/credentials and HTTP module boundaries.

Record the operating benefit and remaining responsibilities before selecting
each migration. No HA or recovery requirement should be invented to justify
it. The [storage direction](identity-and-transport.md#storage-direction) now
records these starting decisions and the conditions for reconsidering them.

### Discovery native images verified

The 0.1.5 native image publication completed with a 310-second compile/export
and 412.49-second total Job time. Metadata-only reuse verified accepted source
`6137dabfa7b8807ee3c0c095353704c2dc75b8b7`, exact digest, Linux amd64 platform,
and source labels for both images. Agent digest is
`sha256:c35658231ba79950b776002de0f5b1007e51062e4464f249a5334935673026b6`;
Runs digest is
`sha256:acc64321e07459045d36485b2b4a464f466c2eaf176bb613b7eaedce0e4a1f23`.
The owned publisher Job, pods, and lock are absent; cache PVC remains.

An isolated paired runtime canary used temporary emptyDir data directories and
the existing approved environment Secret references. Both containers became
ready, linked agent info reported 0.1.5 and the submission tool, agent page and
Runs health passed, and anonymous info, valid submission, and internal submission
requests were denied. Submission denial matched the structured error contract.
The pod was excluded from the public Service selector. The temporary pod was
removed and original Discovery pod UID/readiness preserved. No model request,
authorized submission, or live Delivery write ran in this canary.

Two earlier harness attempts failed: the agent entry point has `adam-info`
rather than `--version`, and an empty submission body triggers validation before
authorization. Both temporary pods were reconciled as absent before the final
canary. The final check uses linked version/tool information and a well-formed
unauthenticated payload. Receipts and script are in the private
`adam-0.1.5-native-h45g_orj` directory above; no runtime secret values were read
or copied. The example lock consumes the verified existing image digests.

The live Discovery remains 0.1.4. Keep the submission capability allowlist empty
until private bridge HTTPS and client trust are implemented and validated.
The four-platform CLI workflow `36340237519` is still running at this checkpoint;
native images and a CLI tag are not proof of published CLI release assets.
Storage choices remain the reasoned per-module decisions above, with no
PostgreSQL implementation or data transition started.

### Sandboxes and Foundations naming

Andrew corrected the AX/Substrate runtime name to Sandboxes, reserving Run
for what sits outside the cluster rather than the local execution layer.
This supersedes the earlier Run-module label. Existing `adam-runs` API/state
and Deliver's branch-based Run records remain where they are; the naming
decision does not implement an external Run service or move metadata.

Foundations is the proposed deployment group for backing stores and Git/object
storage, including PostgreSQL, Redis, MongoDB, ClickHouse, RustFS, and WALGIT
where selected. It adds no monolithic process, shared database ownership, or
new repository. Knowledge is reserved for a future information-curation
capability, if needed. Release is already a separate Rust HTTP service/CLI
with its own repository and pinned 0.1.1 image. It is not permanently deployed;
the live promotion path remains a readiness gate.

Discover 0.1.5 CLI publication is now verified. Workflow `36340237519` passed
at accepted `6137dabfa7b8807ee3c0c095353704c2dc75b8b7`; the remote `v0.1.5` tag
matches that commit. All nine expected assets exist; four platform archives
match their individual and combined checksums, and the downloaded Darwin ARM
CLI reports 0.1.5. Private verified receipt is
`/var/folders/62/mqlh748s4cjb702v4vn2g4300000gn/T/adam-015-cli-release-7bl2c77a/receipt.json`.
System PR 43 merged at `305053c55b52e91d7240cecf6ce05f3c7f6e8838`, tree-equal
to tested head `fea54bb3cc5e8a893af05bb3fea2b6f5ffa73498`. Images are published
and pinned; the live Discover remains 0.1.4 and module TLS/trust is unfinished.
The duplicate main CI run `36340199715` for the exact accepted/tested tree was
cancelled to free the release runner; no other team's CI or release run was
cancelled. These completed publication checks supersede earlier pending CLI
status in this handoff.

### Current module names

Andrew selected Discover, Deliver, Release, Signals, and Sandboxes as the
module names, with Foundations grouping the supporting services. These names
supersede Discovery, Delivery, and Releases in earlier handoff entries.
Repository names, API paths, image names, and deployment identifiers are
unchanged by this documentation update.

### Foundry and Local priority

Andrew approved branch-first delivery through two scoped local Compose
installations. This supersedes Cloud deployment as the immediate milestone.
Foundry builds the system into Local; Local must build Hello, Calculator, and
Notes through real agents, feedback, previews, and digest-only promotion.
The current implementation and actual validation are recorded in
[the local running plan](local-progress.md). Cloud, AWS, AX parity, HA, recovery,
and datastore migrations remain deferred.
