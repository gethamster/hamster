# GCP system handoff

Base status checked on 2026-09-24 at 23:37 UTC; the Horde canary was checked on
2026-09-25 at 01:03 UTC. This is a handoff snapshot, not a
readiness certificate. Recheck repository heads, Kubernetes state, and the
[readiness gates](readiness.md) before changing or deploying anything.

## Mission and decisions

Build one GCP installation from five independently runnable repositories:
[Adam](https://github.com/gethamster/adam) for Threads, Briefs, feedback, and
human interaction; [Horde](https://github.com/gethamster/horde) for durable Runs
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
| system | `/Users/andrew/code/system` | `76d4c01964bde89d4dc13ea5f6961a5accbc2a68` |
| Adam | `/Users/andrew/code/adam` | `8a8e63fa1fd508d64ce605f39f7b1343bcb424d7` |
| Horde | `/Users/andrew/code/horde` | `18718650381a2ed0de82d6ec2bc39ccd25ad9ba8` |
| Releases | `/Users/andrew/code/releases` | `f16ca38b1d6aeeb393255d37ee72ed6a636593ce` |
| Signals | `/Users/andrew/code/signals` | `625035f4935333263f3b9accac24c759845f393e` |

Fetch `main` in each repository before use. The
[example image lock](../images.lock.example.json) pins published digests, not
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
  pod readiness, not Horde worker enrollment or Docker capability.
- `hamster-observability` has a private ClickHouse Service and a 1/1 ready
  single-replica StatefulSet, pinned to
  `clickhouse/clickhouse-server@sha256:42acb460c63b4e76b64bea7798b9e414178d59ef42eb92e86fe2abf7ceb6c51c`.
  Its 50 Gi volume is bound and its ingress policy admits Signals pods in
  `hamster-system`. Helm release `clickhouse` is deployed at chart version
  `0.1.0`, revision 1. The live manifest matched the merged chart.
- A temporary Signals pod using the pinned product image in `hamster-system`
  wrote an observation through the private ClickHouse Service (HTTP 202) and
  read back the same observation ID (HTTP 200). The canary pod and Secret were
  removed. The `hamster-system` namespace currently has no permanent product
  workload or Secret.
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

1. **Horde and AX:** Supply the chart's private network Secret and complete
   mTLS certificate enrollment. The chart can bind Horde to its current Pod IP,
   and a temporary live controller passed daemon and bridge readiness using a
   dedicated canary CA. `runtime create` stopped at Horde's HTTPS-or-loopback
   requirement because AX's private Services expose HTTP. The chart now has
   opt-in Kubernetes API loopback tunnels with exact-pod RBAC; configure current
   API and router pod names via `ax_management_tunnels`. On 2026-09-26 CLI
   authentication expired before their live canary. Andrew must run
   `gcloud auth login` himself, then recheck cluster state and prove an
   authenticated Horde worker can serve a project Run. Then prove a sandbox
   can clone, build Docker software, run tests and Compose, and commit. Exercise
   two tenants sharing subscription accounts under explicit grants and budgets,
   plus a 30 GiB cache, cleanup request, scheduling pause, lost worker, and
   uncertain reservation. The temporary canary release, Secrets, and PVCs were
   removed after this check. See [AX gates](ax.md). Ready WorkerPool pods alone
   do not pass this step.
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

## First actions on resume

1. Read this file, [readiness](readiness.md), the five repository instructions,
   and the current PRs. Fetch `origin/main` in every checkout. Preserve other
   agents' work and use separate branches or worktrees for edits.
2. Recheck the live cluster with the exact context and project above. Confirm
   ClickHouse 1/1 and that `hamster-system` has no permanent workloads before
   claiming a stack deployment.
3. Start the Horde enrollment/Docker/cache canary and WALGIT policy setup in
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
worker enrollment and WALGIT branch policy. Coordinate versioned interfaces
with the Adam and Releases agents. Use only the Google Cloud CLI, keep secrets
out of Git, skip AWS, HA, and recovery work, and ship tested changes through
the repositories' PR, merge, and established release workflows. Report exact
remaining external inputs rather than marking an unproven canary complete.
