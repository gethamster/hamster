# Interchangeable sandbox runtimes: implementation plan

Decision record: [ADR 0013](../../adr/0013-interchangeable-sandbox-runtimes.md).
Source base: `oss-system` `593eac81`, `oss-sre` `59acf34`, `oss-openshell`
`f995f08`, `oss-openshell-kata` `3882976`. Paths are relative to the named repository.
`docker` and `standard` are the runtime class names the code uses
(`packages/sandbox-access/src/runtime.rs:5-20`). `docker` is the Kata gateway.

## Summary

| Phase | Outcome | Repos | Effort |
|---|---|---|---|
| 0 | Gate first: per-class delivery-thread conformance blocks promotion. The live #675 policy defect is fixed. | oss-system, oss-sre | 4–6 days |
| 1 | Access is the only runtime-aware component and the only writer. It seeds profiles from the release, fans every write out, and reconciles and backfills. Studio becomes runtime-blind. §6d is deleted. | oss-system, oss-sre | 7–10 days |
| 2 | OpenShell runs N compute-driver slots in one gateway and store, with a durable per-sandbox driver. | oss-openshell, oss-openshell-kata | 10–15 days |
| 3 | Live installs move to one gateway: the `standard` gateway is drained into the unified store through the transfer journal. | oss-system, oss-sre | 6–9 days |
| 4 | Deletion: the relay, the second gateway units, reference markers, the reconciler and the `docker_*` enrollment fields. | all | 2–4 days |

Phases 0 and 1 stand on their own and fix Foundry and hosted dual tenants for good
under the two-gateway topology. Phases 2–4 remove the topology. The estimates are
for one engineer familiar with the code, excluding review latency and release
cadence.

## Findings that drive the order

1. **The #675 profile copy cannot pass Access.** `mirror_profile` sends
   `GetProviderProfile` and then `ImportProviderProfiles` for fixed ids such as `github-user`
   (`apps/studio/server/crates/studio-identity/src/sandbox_access/providers.rs:122-160`).
   For Studio callers, `accept_library` runs first (`packages/sandbox-access/src/policy.rs:282-288`)
   and fails anything that is not `system-profile-<32hex>` with "only connection-owned
   profiles" (`packages/sandbox-access/src/policy/library.rs:28-38`). The refusal comes
   before the gateway is asked, so a profile an operator already copied by hand does
   not help. In dual mode, `save()` returns the mirror error even when the primary
   write succeeded (`sandbox_access.rs:320-334`). This is derived from the code;
   confirm on Foundry (`storing a GitHub credential failed` after the operator
   mirror ran) before phase 0 merges.
2. **Library connections are never backfilled.** Only `connect` and `replace` write
   `standard` (`providers.rs:162-216`). The hourly job covers `github-user-*` and
   `claude-sub-*` only (`apps/studio/server/src/github/tokens.rs:181-246`).
3. **No test runs two gateways.** The Access proxy fixture has `standard_runtime: None`
   (`packages/sandbox-access/tests/proxy.rs:295`). The only dual live test is an
   ignored manual gate without credentials, GitHub or Claude
   (`apps/agent/src/openshell/live_tests.rs:35-77`).
4. **Promotion to General does not re-check qualification**
   (`oss-sre scripts/track_rollout.py:256-273,290-293`). The live fixtures exercise
   one sandbox on whichever class is the default (`scripts/release_preview_fixture.py:118-130`,
   `scripts/release-public-smoke.mjs:579-585`).
5. **Every fix in oss-sre #258–#264 and #267 was found by hand on Foundry.** None
   was caught before promotion.

## Phase 0: conformance gate and the live defect

Ship the gate before the refactor, so the refactor is proven by it, and fix the
defect that blocks every dual credential write today.

### 0a. Fix the fixed-profile mirror (oss-system)

- `packages/sandbox-access/src/policy/library.rs:28-59`: return `Ok(None)` for a
  `GetProviderProfile` whose id is not connection-owned instead of failing. Then
  `accept_provider` (`policy.rs:495-569`) applies, extended to admit `Get` and
  `ImportProviderProfiles` on `standard` for the fixed set only, by exact id. Keep
  library profiles on the existing `system-profile-*` path.
- Add a two-gateway fixture to `packages/sandbox-access/tests/proxy.rs` (two fake
  upstreams, `standard_runtime: Some(..)`), plus a test that a dual `save()` round
  trip is admitted. This fixture is reused by phase 1.
- This change is replaced by phase 1, which moves profile seeding into Access.
  Merge it only if phase 1 is more than a few days out; otherwise go straight to 1a.

### 0b. Delivery-thread conformance (oss-system)

Add a new live check, `scripts/release_runtime_conformance.py`, driven from the
existing stage runner. For each runtime class the tenant enrolls (read from the
Access enrollment and snapshot `owner_workloads`, `provision.rs:269-282`), it:

1. Ensures the qualification member has a Claude subscription saved through Studio's
   normal provider flow, and a linked GitHub account through the GitHub App.
2. Starts a delivery thread pinned to that class. The owner already sends
   `x-openshell-runtime` from `authority.runtime` (`apps/agent/src/openshell/rpc.rs:66-70`).
   Add a qualification-only placement request through the same owner path, not a
   new API.
3. Inside the `tm-` sandbox: runs `claude -p` (member subscription injection), then
   `git clone`, commit, push a branch and open a pull request against the
   qualification repository as the member (GitHub user token and installation token).
4. Serves and fetches a preview from that thread (`ForwardTcp` through the
   supervisor relay), and makes one broker model call (`model_call_permits` row).
5. Reads Access's parity digest (phase 1) and requires it to be equal across
   classes. Before phase 1 lands, it compares `GetProviderProfile` and
   `ListProviders` names across both gateways through the policy principal.
6. Emits a receipt `{target, runtime, checks{...}, release, evidence}`.

Plug-in points:

- `scripts/release_production_tests.py` `run_stage()` (`:837-958`): after
  `prepare_fixture`, loop over classes and call the conformance check. Attach the
  per-class receipts in `signed_smoke()` (`:695`).
- `scripts/release_tenant_setup.py` `prepare()` (`:162-256`): provision the
  qualification member's GitHub link and Claude subscription. These use existing
  Studio flows and the existing qualification secret source, with no new secret
  mechanism.
- `scripts/release-public-smoke.mjs` qualify block (`:525-600`): add
  `delivery-thread` as a browser-visible check (thread completes with a pull
  request link), once per class.
- `scripts/release_preview_fixture.py` `metadata()` (`:118-130`): send
  `x-openshell-runtime` explicitly, and run once per class.
- CI: unit tests for the new script in `.github/workflows/check.yml` `system-runtime`
  (`:188-197`); runtime install in `release-tracks.yml` (`:151-168`); scope in
  `scripts/check_scope.py` (`:35-46`).

### 0c. Promotion rule (oss-sre)

- `scripts/track_tests.py`: `CHECKS` (`:10-11`) gains `delivery-thread`, and
  `validate_receipt()` (`:150-177`) requires one passing `delivery-thread` entry per
  class in the entry's runtime set. The runtime set comes from
  `sandbox-runtime/release_cohort.py` `public_config()` (`:803-812`), which already
  knows whether the standard cohort is present.
- `scripts/track_rollout.py`: `promotion_step()` (`:256-273`) and the promotion branch
  of `publish()` (`:290-293`) re-verify the source track's per-class receipts for the
  exact artifacts being promoted. This closes the early-release to General gap.
- `standalone/MANUAL_RELEASE.md` §9 (`:323-329`): replace the prose checklist with
  "run the conformance check against the installation; every class must pass". The
  same script runs against a standalone host with its endpoint and identity.
- Standalone coverage: add a standalone canary host to developer-preview so dual
  standalone (rootless Podman plus Kata on one host) is live-qualified, not only
  configuration-verified (`docs/release-tracks.md:44-46`). See open question 3.

## Phase 1: Access owns runtimes; Studio writes once

### 1a. Access seeds the release's provider profiles (oss-system, oss-sre)

- Ship the fixed profiles in the Access image. In `packages/sandbox-access/Dockerfile`,
  copy every `apps/studio/server/examples/thread-minion/*.profile.yaml`
  (`claude-subscription`, `github-user`, `github-installation`, `anthropic`,
  `google-vertex-ai`, `openrouter`, `tuara`) to `/usr/share/system/provider-profiles/`. The profile set is then pinned with the
  Access image digest in the release, needing no operator step.
- `packages/sandbox-access/src/config.rs`: add `provider_profiles_dir` (default to that
  path) and validate that the set parses.
- New `packages/sandbox-access/src/profiles.rs`: `ensure_fixed_profiles(app, runtime)`
  imports any missing profile and updates any whose spec differs. On `docker` the
  profile is applied as written. On `standard` it is applied as written too: fixed
  profiles already name exact binaries, so they are process-scope valid. Call it from
  `enroll_runtime` (`provision.rs:286-361`) before templates, so it runs on every
  enrollment, image change and first enable.
- Delete:
  - `oss-sre standalone/MANUAL_RELEASE.md` §6d profile paragraph (`:273-275`), and move
    the misplaced HMAC retirement block (`:276-285`) back to §6c;
  - `distribution/cloud/README.md:69-72` (manual import);
  - `packages/system/src/dev/gateway.rs:230-258` `ensure_profiles` and its call in
    `dev/stack.rs:486` (cargo dev enrollment now seeds them);
  - `.agents/skills/provider-profiles/SKILL.md` step 3 ("Import the profile … as an
    operator step"), rewritten to "add it to the Access profile set".

### 1b. Studio writes once, Access applies to every class (oss-system)

Studio:

- `apps/studio/server/crates/studio-identity/src/sandbox_access.rs`: remove `dual`,
  `runtime`, `for_runtime`, `mirror_shared`, `mirror_claude`, the dual branches of
  `save` and `delete`, the `standard` guard in `configure_refresh`, and the
  `SYSTEM_SANDBOX_RUNTIME_MODE` check in `require()`. Remove the dead `save_claude`.
  Requests carry no `x-openshell-runtime`.
- `.../sandbox_access/providers.rs`: remove the dual branch in `connect_provider`
  (`:162-216`) and `revoke_provider` (`:428-447`), plus `mirror_profile` and
  `standard_profile` (`:122-160,473-499`). Keep `connect_provider_one` as the single
  write.
- `apps/studio/server/src/github/tokens.rs`: remove `mirror_member_providers` and the
  hourly tick (`:181-246`). Keep `rotate_due`.
- `distribution/tenant/templates/workloads.yaml:48-50` and its test
  `distribution/tenant/tests/test_chart.py:84`: drop `SYSTEM_SANDBOX_RUNTIME_MODE`.
  `oss-sre standalone/runtime.py:534-535` and `tenant-kubernetes/delivery_thread_owner.tf:35-44,72`
  stop setting it.

Access (`packages/sandbox-access/src/proxy.rs`):

- For Studio caller methods (`policy.rs:108-120`), a request with no runtime header
  means "the workspace". Access forwards to the credential authority (`docker`)
  first, exactly as today.
- On success, Access applies the class translation to every other class through the
  policy principal:
  - **Providers.** Replace each credential value with `openshell:shared-credential`
    and drop refresh material.
  - **Library profiles.** Re-resolve the recipe with
    `system_provider_library::resolve_for_scope(.., ExecutionScope::Process)`, using the
    annotations Studio already writes (`system.library/method/config`). This is the
    same logic as `standard_profile`, moved from Studio into Access.
  - **Deletes.** Fan out with `allow_missing`.
  - **Refresh methods.** Only the authority; refused elsewhere, as today (`proxy.rs:145-157`).
- The result returned to Studio is the authority's result. A secondary failure is
  recorded as parity debt for the reconciler; it is not surfaced as the user's
  failure, because the authority holds the truth.
- A header naming a class on a Studio method becomes an error, so no client can
  write one class only.

### 1c. Parity reconciler and digest (oss-system)

New `packages/sandbox-access/src/parity.rs`, spawned from `main.rs` (Access has no
background loop today, `main.rs:7-43`):

- For each bound tenant, at start, after enrollment, on recorded parity debt, and every
  10 minutes:
  - read the authority's profiles, providers (names, types, credential keys; never
    values) and templates;
  - read every other class;
  - create, update or delete on the other classes until they match, applying the
    1b translation.
- Templates: converge every placement on every class whenever any class converged one
  (fixes the on-demand gap at `proxy.rs:220-242`).
- First enable is just the same diff against an empty store. This replaces the
  operator mirror script and the hourly Studio backfill, and covers `system-provider-*`,
  `github-repo-*` and installation providers in `owner_installation_providers`
  (`config.rs:168`).
- Publish `GET /v1/tenants/{t}/parity` → `{classes, digest_per_class, debt}`. The
  digest hashes the sorted (kind, name, type, profile version, credential keys)
  tuples. Use it in:
  - `oss-sre standalone/runtime.py` `health_check()` (`:2188-2201`): unhealthy if
    the digests differ for more than one reconcile interval;
  - the phase 0 conformance check (step 5);
  - `snapshot.rs` fingerprint, beside `owner_workloads`.

### 1d. Access internal cleanups the contract needs

- `proxy.rs:158-174`: resolve the route before choosing `Policy` and `OwnerRules`, so
  a pinned `standard` sandbox is checked against `standard` rules, not `docker`.
- `store.rs:135-184`: release the route on a confirmed `DeleteSandbox`, as well as in
  `release_abandoned_create`.
- `config.rs`: rename the closed `Docker`/optional `Standard` shape to a `runtimes`
  list of `{class, gateway_endpoint, sandbox_image, sandbox_resource_profile,
  owner_placements, project_placements, credential_authority: bool}`. Exactly one
  entry is the authority. This removes the base-endpoint aliasing in
  `for_runtime` (`config.rs:186-204`, relied on by `provision.rs:102-106`). The
  release manifest (`oss-sre standalone/runtime.py:769-793`) emits the list.

### Phase 1 stop-gap disposition

| Stop-gap | Disposition |
|---|---|
| #675 Studio `mirror_shared`, `mirror_profile`, `standard_profile`, dual `save`/`delete`/`connect_provider`/`revoke_provider`, `mirror_member_providers` | Removed in 1b and 1c. |
| #673 refused create retry (`proxy.rs:343-386`, owner `renew_refused_creation`) | Kept. It is contract behaviour (idempotency and retry). |
| #674 grant change reboot (`apps/agent/src/minion_owner/mod.rs`) | Kept. Contract behaviour. |
| #670 template converge (`templates.rs:227-242,260-281`) | Kept, and extended to every class by 1c. |
| oss-sre #267 `DelegateSubgroup=service` | Kept. The Podman driver needs it in every topology. |
| oss-sre #258–#264 | Kept. They are activation fixes, not parity. |
| Operator profile and provider mirror script on Foundry | Retired. 1c performs it on first start. |

## Phase 2: one gateway, N compute drivers (oss-openshell, oss-openshell-kata)

Start with a 2-day spike that answers open question 1 (provider profile binaries on
Kata) and proves the per-driver reconcile.

- `crates/openshell-core/src/config.rs:301` and `crates/openshell-server/src/config_file.rs:132`:
  replace the single `compute_driver` with `compute_drivers = [..]` and
  `default_compute_driver`. Reverse the rejection test (`config_file.rs:1229-1233`).
  Keep `[openshell.drivers.<name>]` tables as they are. Amend RFC 0003 and write the
  change as an implementation of RFC 0004's multi-driver selection.
- `crates/openshell-server/src/lib.rs:1578-1702,1861-2016`: the registry builds one
  `ComputeRuntime` slot per configured driver. `ServerState.compute` becomes a set of
  slots with shared store, index, watch bus, locks and gates. Gateway-wide singletons
  (`supervisor_host`, isolation backend, rootfs staging; `lib.rs:1939-1966`) are bound
  to one named slot.
- `crates/openshell-server/src/compute/mod.rs`:
  - write the driver annotation (`:71`) on every create, not only for authenticating
    drivers (`:1804-1809`, `persist_runtime_binding` `:2699-2730`);
  - route the ~20 direct driver calls through `slot_for(sandbox)`;
  - scope `reconcile_store_with_backend` (`:5434-5493`) to records owned by the listing
    driver. This is the critical fix, because today it would prune the other driver's
    sandboxes;
  - run one watch loop per slot (`:4014,4892`) and per-slot startup recovery;
  - readiness uses the sandbox's driver (`:3085,3805,5687`).
- `proto/openshell.proto:1169-1183`: add `compute_driver` to
  `SandboxWorkloadTemplateSpec`. `grpc/sandbox.rs:560-882` resolves the slot from the
  template, else the default. Staging tokens and telemetry use the selected slot
  (`grpc/sandbox.rs:630`).
- Fan out `ensure_workspace` and `delete_workspace` to every slot. `AuthenticateSandbox`
  routes by the stored driver (`grpc/auth_rpc.rs:134-150`).
- `GetGatewayInfoResponse.compute_drivers` (`openshell.proto:973-975`) returns every slot.
- `oss-openshell-kata src/policy.rs:240-261`: per the spike, either accept
  process-scoped provider profiles and enforce them at sandbox scope (the VM is the
  boundary), or have the gateway widen binaries for a driver that reports no
  binary-identity support. The store keeps one profile.
- Tests: two in-process fake drivers in one gateway, covering create on each, restart
  recovery, a reconcile that prunes only its own records, workspace fan-out, and one
  provider attached to sandboxes on both.

## Phase 3: migrate live installs to one gateway

The existing primary (`docker`, `gateway.db`) becomes the unified gateway, because it
already holds every secret and refresh state. No credential moves.

1. **Release N (additive).**
   - `oss-sre standalone/runtime.py` `gateway_config()` (`:1314-1342`) adds a `podman`
     driver slot to the primary gateway, with the Podman table from
     `standard_gateway_config()` (`:1345-1360`). The default driver stays `openshell-kata`.
   - Hosted: `sandbox-runtime/gateway.py:122,213-230` adds the `kubernetes` slot to
     the Kata gateway.
   - The `standard` gateway keeps running.
   - Access config gains, for class `standard`, a second destination
     `{gateway: primary, driver: podman}` beside the legacy gateway.
   - Templates for class `standard` are created in the primary store under distinct
     names (`thread-minion`, `team-workspace`, `system-agent`, `snap-*` for
     `standard`; the `*-docker` names for `docker`). The enrollment response keeps its
     existing pin fields (`provision.rs:269-282`), so the agent needs no new contract.
2. **New creates go to the unified gateway.**
   - `select_runtime` (`proxy.rs:388-431`) pins a new `standard` sandbox to the
     unified destination.
   - Route pins gain the destination gateway. Pins without it keep meaning their
     original gateway (the same rule as for routes from before routing,
     `proxy.rs:407-409`).
3. **Drain.**
   - Each sandbox pinned to the legacy `standard` gateway moves through the
     existing transfer journal (`apps/agent/README.md:105-115`): journal source and
     destination, quiesce, transfer `/sandbox`, verify, commit. The destination class
     is still `standard`, so only the gateway changes.
   - Idle `tm-` threads move on next start. `tw-` workspaces move at the next owner
     reboot (the #674 path), or by an explicit owner drain bounded per tick.
   - Interrupted moves keep their source, as the journal already guarantees.
4. **Retire.**
   - When the legacy gateway lists no sandboxes, the parity digest of the unified store
     is the only digest.
   - The release after that removes the `standard-gateway` and `credential-relay` units
     (`runtime.py:931,933,935-939`; `updates.py:45,264-269,376-385`) and the hosted
     equivalents.

**Rollback.** Until step 4, the legacy gateway, its pins and the relay keep working.
Rolling back release N leaves unified-store `standard` sandboxes that the previous
Access cannot route. So release N's rollback window is limited to before any new
create. Ship step 1 and step 2 as separate releases: N adds the slot, N+1 routes
creates. Then N can roll back freely, and N+1 rolls back to N with drain paused.
Phase 1's reconciler keeps both stores at parity throughout, which is what makes a
paused drain safe.

**Foundry.**
- Phase 1 alone repairs it: on the first start, the reconciler backfills the library
  connections, and the digest goes green.
- Phase 3 then drains its `standard` gateway.
- Snapshot the data disk first (`MANUAL_RELEASE.md` §6).

## Phase 4: deletion

- oss-system:
  - `packages/sandbox-credential-relay/` and its build in `packages/sandbox-access/Dockerfile`;
  - the fan-out translation and `parity.rs`, keeping the digest computed from the one store;
  - the `docker_*` enrollment and snapshot fields, after the agent reads class-keyed
    `owner_workloads` only;
  - the `openshell:shared-credential` handling;
  - the `SYSTEM_AGENT_OPENSHELL_DOCKER_*` env, in favour of `owner_workloads`.
- oss-sre:
  - `standard_gateway_config`, `credential_relay_config` (`runtime.py:1345-1367`),
    their units and the 29672/29673 probes (`runtime.py:2198-2201`, `updates.py:376`);
  - `tests/test_standalone_delivery_threads.py:189-260` rewritten for the slot model.
- Docs:
  - `packages/sandbox-access/README.md:128-162`;
  - `apps/agent/README.md:96-115`;
  - `oss-sre standalone/README.md:102-129`;
  - `sandbox-runtime/README.md:38-57,284-305`.

## Risks

| Risk | Mitigation |
|---|---|
| The conformance check needs a real Claude subscription and a GitHub test org per qualification target. | Use one qualification member and repository per stage, provisioned through the existing qualification secret source. Pull requests are opened and closed by the check. |
| Phase 1 fan-out doubles provider write latency on Studio's path. | Secondary writes are synchronous, but failures become parity debt instead of user errors. The reconciler converges within one interval. |
| A Studio write that succeeds on the authority but fails on a secondary leaves a window where a `standard` thread cannot attach the provider. | The owner create path asks Access for parity debt for the attached provider names and triggers a reconcile before create; it fails retryably, not permanently. |
| The phase 2 fork diverges from upstream RFC 0003. | Shape it as RFC 0004's multi-driver selection and propose it upstream. Keep the change inside `compute/` and `lib.rs`. |
| Per-driver reconcile is wrong and prunes sandboxes. | Phase 2 spike test first. Gate behind conformance on a developer-preview tenant before any live install gets two slots. |
| Transfer drain of long-lived `tw-` workspaces loses unmanaged processes. | The journal already fails closed on unprovable quiescence (`apps/agent/README.md:116-121`). Drain retries at the next reboot. |
| Kata cannot honour process-scoped profiles. | The phase 2 spike decides before any phase 2 code. The fallback is per-driver widening inside OpenShell; the store still holds one profile. |

## Open questions

1. Provider-profile binaries on Kata (ADR open question 1): what is the spike's answer?
2. Template names per class in one store: confirm `*-docker` suffixes against the
   agent's pin handling (`SYSTEM_AGENT_OPENSHELL_DOCKER_WORKLOAD_TEMPLATE`).
3. Which host serves as the standalone developer-preview canary, and who owns it?
4. Should `docker` stay the default for installs whose release declares only one
   class? The contract says the release declares classes and conformance runs them
   all. A single-class install is then a release that declares one, not a mode.
5. The qualification member's Claude subscription: is a shared test subscription
   acceptable under the subscription's terms, or does each target need its own?
