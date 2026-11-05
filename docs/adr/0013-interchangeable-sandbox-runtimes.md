# ADR 0013: Interchangeable sandbox runtimes

Status: proposed, 5 November 2026. Source base: `oss-system` main `593eac81`,
`oss-sre` main `59acf34`, `oss-openshell` main `f995f08`, `oss-openshell-kata`
`3882976`. The phased plan, file-level changes, migration and effort are in
[`docs/investigations/runtime-parity/README.md`](../investigations/runtime-parity/README.md).

## Context

An installation can run sandboxes on two runtime classes. The code names them
`docker` and `standard` (`packages/sandbox-access/src/runtime.rs:5-20`):

- **`docker`** is the original gateway. It is Kata VM-isolated and can run Docker.
  On standalone hosts it is `https://127.0.0.1:29670` with
  `compute_driver = "openshell-kata"` (`oss-sre standalone/runtime.py:923,1314-1342`).
- **`standard`** is the "normal" gateway. Standalone hosts use rootless Podman on
  `:29672` (`runtime.py:933,1345-1360`); hosted tenants use the `kubernetes` driver
  (`oss-sre sandbox-runtime/gateway.py:213-230`). It is the default for new sandboxes
  (`packages/sandbox-access/src/config.rs:214-220`). A sandbox moves to `docker` only
  when it needs a Docker daemon (`apps/agent/README.md:105-115`).

Each class is a **separate OpenShell gateway with its own store**. Workspaces,
members, provider profiles, providers, workload templates and mutation admissions
exist once per gateway. Parity between the two stores depends on several
independent writers, none of which owns it:

| Object | Writer today | Gap |
|---|---|---|
| Workspace, members, `system-agent` and owner templates | Access enrollment, once per gateway (`provision.rs:257-264,286-361`) | On-demand template convergence touches only the chosen gateway (`proxy.rs:220-242`). |
| Fixed provider profiles (`claude-subscription`, `github-user`, `github-installation`) | Operator, by hand, one gateway only (`oss-sre standalone/MANUAL_RELEASE.md:273-275`) | Never imported into `standard`. #675's copy step (`studio-identity/src/sandbox_access/providers.rs:122-160`) is refused by Access policy, which admits only `system-profile-<32hex>` ids (`packages/sandbox-access/src/policy/library.rs:28-38,40-59`). |
| Library profiles and providers (`system-profile-*`, `system-provider-*`) | Studio, once per gateway, with a separately resolved process-scope recipe for `standard` (`providers.rs:162-216,473-499`) | Connections made before dual mode are never backfilled. |
| Member and installation providers (`claude-sub-*`, `github-user-*`, `github-repo-*`) | Studio `save()` plus an hourly backfill (`sandbox_access.rs:311-368`, `apps/studio/server/src/github/tokens.rs:181-246`) | Installation tokens wait for the next rotation. Dual writes are not atomic. |
| Refresh authority | Studio, header omitted so Access defaults to `docker` (`sandbox_access.rs:444-481`, `proxy.rs:145-162`) | Implicit. |
| Credential values on `standard` | `sandbox-credential-relay` resolves references through the primary's operator API (`packages/sandbox-credential-relay/README.md`) | Broker-only and token-grant credentials fail closed. |

Studio is configured for this by `SYSTEM_SANDBOX_RUNTIME_MODE=dual`
(`sandbox_access.rs:140-208`). The standalone release manifest sets it
(`runtime.py:534-535`), and so does the tenant chart when
`native.dockerGuestImage` is present (`distribution/tenant/templates/workloads.yaml:48-50`).

No qualification exercised a delivery thread on both classes. The live release
fixtures run one preview sandbox and one Chief tool call, implicitly on whichever
class is the default (`scripts/release-public-smoke.mjs:525-600`,
`scripts/release_preview_fixture.py:118-130`). Early-release to General promotion
re-checks only structure, not qualification (`oss-sre scripts/track_rollout.py:256-273,290-293`).
Standalone dual installs are only artifact- and configuration-verified
(`docs/release-tracks.md:44-46`).

The Foundry upgrade to `standalone-v0.1.52` on 5 November 2026 hit this gap six
times in a row: no profiles on `standard`, providers missing on `standard`, an
unretryable refused create (#673), rootless Podman cgroups (oss-sre #267), template
mismatch on an image change (#670), and a stale grant after rebind (#674). The
first two are the parity gap itself. The other four are lifecycle behaviour that
had never been exercised on the new class.

## Decision

### 1. Runtimes are placement classes of one workspace, not separate installations

A runtime class is a property of one sandbox, chosen at creation and fixed for its
life. Everything else (workspace, members, profiles, providers, templates,
admissions and credentials) belongs to the workspace and is shared by every class.

The end state is **one OpenShell gateway and one store per installation, with one
compute-driver slot per runtime class** (option A). The sandbox records its
driver, and the workload template names it. Parity is then structural, because no
second copy of the shared state exists. The credential relay, reference markers,
double enrollment and any parity reconciler go away.

The current OpenShell fork allows one driver per gateway (RFC 0003;
`crates/openshell-core/src/config.rs:301`). Supporting N drivers is a bounded
change: the store, admissions, providers, supervisor relays, preview and
port-forward are already driver-agnostic. The per-driver state sits in one struct
(`crates/openshell-server/src/compute/mod.rs:908-943`), reached from about 20 call
sites. Upstream RFC 0004 already plans multi-driver selection. One hazard has to
be fixed: store reconciliation must be scoped per driver, because today it prunes
every record its single driver does not list (`compute/mod.rs:5434-5493`).

### 2. Until then, and in the end state, Access is the only runtime-aware component

Studio is runtime-blind. It writes each workspace object once, with no
`x-openshell-runtime` header, and holds no runtime mode. Access owns:

- the declared set of runtime classes, which comes from its operator configuration,
  which in turn comes from the signed release;
- the translation from a workspace object to what each class needs;
- seeding the release's fixed provider profiles;
- parity, including the first time a class is enabled.

While two gateways still exist (phase 1), Access applies each write to every
gateway, starting with the credential authority. A parity reconciler in Access
diffs and repairs the stores and backfills everything when a class is enabled.
It then reports a parity digest that health checks and qualification read.

After option A, the same Access interface writes once, and the reconciler becomes
the migration verifier and is then deleted.

Option B (Access fan-out plus a reconciler as the permanent design) was rejected
as the end state. It keeps N stores that can diverge and N admission ledgers for
one request id (`oss-openshell crates/openshell-server/src/grpc/mutation_replay.rs:217-226`).
It also keeps a relay that cannot carry broker-only or token-grant credentials.
It only detects the class of failure; it does not remove it.

A composite external driver that multiplexes Kata and Podman behind one driver
socket was also rejected. It would have to report one capability snapshot for
drivers whose readiness reporting, lifecycle ownership, default image and
admission policy differ.

### 3. The runtime contract

Every runtime class an installation enables must provide all of the following for
System. Anything not listed as an allowed difference must behave identically.

| Capability | Contract | Owner |
|---|---|---|
| Workspace | One tenant workspace with the same id and labels, owned by Access. | Access enrollment |
| Members | Exactly the tenant runtime principal (User), the policy principal (Admin) and the owner (User). Retired subjects are removed. | Access enrollment |
| Fixed provider profiles | Every profile in the release's profile set (`claude-subscription`, `github-user`, `github-installation`, and the installation model profiles in use), at the release's version, present before any provider of that type is written. | Access, from the release |
| Library provider profiles | `system-profile-<id>` for every active Studio connection. The class-specific recipe (process scope where binary identity is enforced) is derived by Access from the one recipe Studio resolved (`system_provider_library::resolve_for_scope`). | Studio writes once; Access translates |
| Member, installation and model providers | Every provider name the owner may attach (`claude-sub-*`, `github-user-*`, `github-repo-*`, `system-provider-*`, `owner_installation_providers`) exists in every class and resolves to the same credential value at injection time. | Studio writes once; Access applies |
| Credential storage and refresh | Secret material and refresh state live only in the credential authority, the original gateway's store. Exactly one refresh loop exists. No other store holds a secret. | OpenShell; Access routes refresh writes |
| Workload templates | `system-agent`, `thread-minion`, `team-workspace` and every configured or on-demand `snap-<14hex>` exist for each class at the release's image, resources and policy. They are converged on every class whenever any class converges them (enrollment, image change, owner create). | Access |
| Placement | A sandbox's class is chosen once (`standard` by default; `docker` on request), pinned before any remote mutation, and never changed in place. A move to `docker` is a new sandbox through the transfer journal. | Access route pin; agent owner requests the class |
| Lifecycle | Create, start, stop, delete, exec, SSH, `ForwardTcp`, readiness, suspend, idle, ready and remove behave the same on every class, and suspend, idle, ready and remove cover every class. | OpenShell drivers; Access |
| Preview and port forward | Served through the supervisor relay with the same authorization and the same configured image/template/version tuple check. | OpenShell; agent |
| Idempotency and retry | A request id is replayable on the class it was admitted on. A definitely refused create may be retried under the same name with a new request id; the name pin is released only after the pinned class reports `NotFound` (#673). | OpenShell; Access |
| Image and template change | An owned template whose spec changed is replaced; a foreign one is refused (#670). | Access |
| Grant change | A workspace whose execution grant changed is rebooted in place so the in-sandbox agent starts with the new grant (#674). | Agent owner |
| Network egress | A provider profile's endpoints are reachable from the sandbox through credential injection on every class. | OpenShell drivers |

**Allowed differences, and only these:**

- Only `docker` runs a Docker daemon.
- Only `standard` enforces per-binary identity in network and provider policy;
  `docker` enforces at sandbox scope because the VM is the boundary.
- The capacity profiles each class admits (`config.rs:396-398`).
- Image digests per class.

A new difference needs an amendment to this ADR and a conformance case.

### 4. Conformance is a release gate

One delivery-thread conformance check runs on every enabled class of every
qualification target. It covers:

- a member Claude subscription used by `claude` inside a `tm-` thread;
- a GitHub clone, commit, push and pull request as the member through the GitHub App;
- a preview served from that thread;
- an installation model call through the broker;
- a parity digest from Access that is equal across classes.

A track promotion requires a passing receipt for each class the release enables,
including early-release to General, which today skips qualification records
(`oss-sre scripts/track_rollout.py:290-293`). Where the check plugs in is in the plan.

### 5. One canonical path

Runtime support is not a mode. Studio's `SYSTEM_SANDBOX_RUNTIME_MODE` is deleted,
and Access's `standard_runtime` option becomes a required list of classes that
the release declares. An installation always runs the classes its release
declares, and conformance always runs all of them. No new authentication, shared
secret, static token or operator shortcut is introduced. The relay's existing
operator mTLS is removed together with the relay in the end state.

## Consequences

- One component (Access) and, eventually, one store own parity. A new workspace
  object type is either shared by construction or rejected by the conformance gate.
- Studio loses its per-runtime code paths: `dual`, `for_runtime`, `mirror_*`,
  `standard_profile` and the dual branches of `save`, `delete`, `connect_provider`
  and `revoke_provider`.
- The fixed-profile import becomes product behaviour. `MANUAL_RELEASE.md` §6d's
  manual import is deleted.
- `oss-openshell` carries a multi-driver change ahead of upstream. It is shaped to
  RFC 0004 so it can be proposed upstream.
- Live dual installs (Foundry, hosted tenants with `dockerGuestImage`) need a
  one-time drain of the `standard` gateway into the unified store. The existing
  transfer journal performs the move.
- Qualification gets more expensive: one delivery thread per class per target,
  and it needs a qualification member with a Claude subscription and a GitHub test
  repository.

## Open questions

1. How Kata enforces provider-profile binaries. Kata rejects any network-policy
   binary other than `/**` (`oss-openshell-kata src/policy.rs:240-261`). In a
   single store one profile serves both classes. Either Kata accepts
   process-scoped profiles and enforces them at sandbox scope, or OpenShell
   widens them per driver. This must be settled by the phase 2 spike.
2. Template naming in one store. Classes need distinct template names (for
   example `thread-minion` and `thread-minion-docker`). The enrollment response
   already carries separate `docker_workload_template` pins
   (`provision.rs:269-282`), so the agent needs no new contract.
3. Where standalone dual qualification runs. Live qualification today uses
   Kubernetes tenants only. A standalone canary host in developer-preview is
   proposed.
