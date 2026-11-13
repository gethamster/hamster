# Release tracks

## Private qualification configuration

The protected release workflow reads `SYSTEM_RELEASE_TEST_CONFIG` into an
owner-only temporary JSON file. It contains the manager HTTPS origin, three
isolated test identities (`preview`, `early-1`, and `early-2`), and the protected
installation identities. Keep this configuration and all credentials outside
Git. The manager must have the same trusted workflow in
`TENANT_RELEASE_TEST_WORKFLOW` and the private protected IDs in
`TENANT_GENERAL_RELEASE_ONLY_IDS_JSON`.

Each test identity supplies an `owner` with the verified platform issuer and
subject, and a `user` with its normal sign-in credentials. Federated sign-in
also supplies the provider's displayed name and exact `issuer_origin`. When the
issuer redirects to a separate login UI, supply that exact `login_origin` too;
the browser submits credentials only to the configured login origin. Each identity must
be distinct. The workflow uses the ordinary tenant creation and authentication
paths. Enrollment retains its original workflow run for retry identity; each
signed smoke also binds the executing run, attempt, and source commit in its
private evidence. Each stage records a fixed tenant deadline. Preview
initialization and qualification share the original two-hour reservation. Fresh early-release
tenants receive their own two-hour lease when first enrolled after promotion;
they do not inherit the completed preview tenant's remaining time. Retries retain the
stage's original deadline, and an expired preview or existing early stage cannot
be extended by retrying enrollment. Isolated dependency cohorts retain their
separate configured expiry, which must also cover the test window.

`protected_standalone` maps each separately operated protected installation to
its operator-supplied project, `report_uri`, and expected instance and
installation IDs. The existing private runtime collector reports the actual
installed descriptor, artifact hashes, track, and root-owned policy. The
workflow requires fresh evidence from that exact installation; it needs no SSH
credential for the protected host and does not update its installed selection. A
protected installation is never enrolled as a test tenant.

For native test tenants, the manager accepts the optional
`TENANT_RELEASE_TEST_OPERATOR_SERVICE_ACCOUNT`. Only an unexpired, explicitly
enrolled test tenant receives temporary operator access and a TCP 22 IAP rule
targeting that tenant's runtime service account. The rule and grants belong to
the tenant's infrastructure state and are removed with it. Customer tenants
and the protected installation do not receive these permissions.

Production qualification uses the existing Kubernetes tenant profile, which
provides OpenShell and preview routing. The process-backed native profile is
verified as an artifact target but cannot qualify those public flows. The
fixture transport verifies the enrolled namespace UID and installed digests,
then obtains a bounded token from its existing service identity and uses the
authenticated OpenShell API. It retains no client secrets and removes temporary
tunnels and credentials. Browser evidence, runtime observations, and scoped
namespace logs and restart diagnostics remain in private immutable release
storage. Failed seed attempts preserve redacted browser diagnostics and partial
workspace identities before temporary files are removed. Seed writes and sign-out
use the installed client UI; any remaining API write uses the header observed
from that authenticated client, bound to its exact installed digest. Track updates affect the enrolled tenant workloads only. Changed shared
dependencies use separate cohort services; the protected installation's shared
OpenShell, Access, preview, and identity services remain unchanged.

For an isolated dependency cohort, supply these fields together in the existing
private qualification configuration:

Operators may instead set the JSON repository variable `SYSTEM_RELEASE_TEST_COHORT`
to exactly these four public fields. The protected workflow overlays them on
`SYSTEM_RELEASE_TEST_CONFIG` while preserving its private test identities, manager
origin, and protected installations. Leave the variable unset to use the existing
private configuration unchanged. Cohort ownership and expiry checks still apply.

- `preview_host_prefix`: `pv-r` followed by the first 12 hexadecimal characters of
  the frozen release digest, without a trailing hyphen. The preview host adds
  `-` and its 32-character identifier. Ordinary previews retain the `pv` default.
- `release_cohort`: the cleanup-only descriptor produced from the applied
  cohort's resource receipt. It binds the release, enrollment workflow run,
  expiry, cluster locations, and resource UIDs; it contains no deployment keys.
- `release_test_services`: the matching service descriptor with cohort endpoints,
  tenant IDs, and the public CA certificate. Do not supply the CA private key or
  an operator's deployment configuration to the release workflow.
- `dependency_images`: the five immutable image references from the applied
  cohort's image configuration, keyed by `access`, `preview`, `gateway`,
  `adapter`, and `nginx`.

Use the [SRE cohort operator guide](https://github.com/gethamster/oss-sre/blob/main/sandbox-runtime/RELEASE_COHORT.md)
to apply the isolated services and generate both descriptors. Their release,
workflow run, expiry, and preview prefix must agree. The workflow refreshes only
the owned cohort Preview service after all tenants in the stage are ready, then
waits for that rollout before starting public browser checks and observation.
It uses the tenants' normal identities and enables no authentication bypass.
Before opening either browser, the workflow snapshots only the two cohort
namespaces identified by the descriptor, verifies their UIDs and release/run
ownership, and resolves every dependency image digest. Signed evidence binds
that baseline to the test interval. Qualification also requires healthy,
unchanged pods and container restart counts, with no unexpected pod or cloud
log errors in those namespaces. Cohort service activity never substitutes for
the enrolled tenants' public-URL checks or successful non-health traffic.

After qualification, the workflow verifies every release-owned tenant deletion
before invoking the SRE cohort cleanup command. That command requires the reserved team and sandbox
namespaces for all three test tenants to be absent and checks each remaining resource's
UID and release ownership before deleting it. Cleanup remains available after
the two-hour expiry. An optional `network_resources` list also binds the cohort
network publisher, inventory, and access rules to their exact names and UIDs.
It accepts at most 16 resources in `openshell-network`, `kata-system`, or the
explicitly allowed cluster-scoped network rules. Shared namespaces, the guard
DaemonSet, and the guarded RuntimeClass remain operator-owned dependencies.
Its verified result is bound into durable cleanup
evidence; a cleanup failure leaves the release incomplete.

## Replace an attempt that never enrolled tenants

If an attempt stops before tenant enrollment, retire its unused dependency cohort
through the owning cleanup commands and retain the cleanup receipt. The pending
release is still unqualified; dependency cleanup does not make it a successful
release or a `failed_cleaned` enrolled release.

Prepare a new catalog entry with a higher source generation and unchanged
destination entry. Check the proposed preview, early, and private-baseline digests
against existing immutable snapshots before accepting the catalog. A previously
signed baseline can occupy a generation above the published channels. Reuse
verified component artifacts when their inputs are unchanged.

After the replacement catalog is reviewed, merged, and signed, use the pinned
SRE tooling to close the old unenrolled candidate:

```sh
python3 release-tools/scripts/publish-tracks.py supersede-unenrolled \
  --digest "$OLD_CANDIDATE_DIGEST" \
  --envelope "$NEW_SIGNED_CATALOG" --public-key "$PUBLIC_KEY" \
  --repository "$SYSTEM_CHECKOUT" --commit "$ACCEPTED_COMMIT"
```

This command verifies the signed catalog against accepted canonical main,
requires a newer source and the same destination, and rejects any candidate
with tenant enrollment. Retrying the same replacement is idempotent. It marks
only the old record `superseded`; it does not publish a channel, delete resources,
or count qualification evidence. Enrolled attempts must finish their existing
cleanup path instead.

Reserve a new cohort with a new workflow owner, resource identities, and lease.
Replace the retired cohort descriptor and tenant-setup bindings before starting
qualification. Do not extend or relabel the old cohort. Run the complete preview
and early-release observations and verify cleanup for the new attempt.

An unrelated retired cohort's protected ingress can remain pending deletion
when live readback confirms distinct resources and no routing reference from
the new path. Keep its cleanup ownership separate; do not remove its protection
or route traffic through it to unblock the new attempt. Coordinate shared
manager, ingress, and guard changes through the current environment owner.

## Isolated manager qualification

The operator may set `SYSTEM_RELEASE_TEST_MANAGER` to a public JSON descriptor
for a separately deployed candidate manager. The existing private
`SYSTEM_RELEASE_TEST_CONFIG` remains unchanged. The descriptor requires
`schema_version: 1`, `project_id: oss-dashboard-512906`, `region: us-central1`,
`service` (a `tenant-manager-candidate-*` service), its live `uid`, canonical
Cloud Run `url`, immutable `image`, `release_id`, `workflow_run_id`, and exactly
the three cohort `tenant_ids`.

The workflow verifies the deployed service, fully ready image/revision and
private invocation policy before minting a token for that origin. The service
must retain `managed-by=dashboard-manager-candidate` and `dashboard-candidate`
labels, plus `system-release-prefix` and `system-release-suffix` containing the
two 32-character halves of the release digest and `system-release-workflow`
containing the enrollment run. Grant the existing release service account
invocation only on this owned candidate.

The candidate must also have its exact `TENANT_RELEASE_TEST_SERVICES_JSON`, a
dedicated candidate state bucket, and `TENANT_PUBLICATION_SCOPE_JSON` containing
`platform-tenant-ingress-<release-prefix>` and the three enrolled tenant IDs.
The guard checks those public settings before any request.

Only those test tenants, their observed operation IDs, and matching canary
receipts use the candidate. Protected-installation reads retain the original
manager URL and caller from the private configuration. Requests outside either
scope fail before obtaining a token. This override does not change production
manager configuration, create credentials, relax cohort expiry, or qualify a
release by itself. Leave it unset for the existing manager route.

## Tenant initialization baseline

If the published general entry cannot provision the test profile, the existing
rollout record may retain a verified initialization snapshot under
`baseline_repair` with `tenant_only: true`. Developer-preview testing creates its
one disposable tenant on that exact general baseline, seeds its workspace, and
then upgrades it to the frozen preview candidate. This snapshot does not replace
the General channel or qualify General release, and it does not change the
protected installation's catalog, binaries, feature flags, or policy settings.

The normal release path qualifies developer preview and early release from
verified public smoke and fresh healthy request traffic. It performs no separate
General qualification, publication, or protected-installation update. Retained
unflagged repair records remain available for the existing verified cleanup flow.
The protected installation must report General; its actual identities, artifact
hashes, descriptor, and flags are compared before and after release work without
forcing them to match a different catalog entry.

## Generate Kubernetes target metadata

`scripts/package-kubernetes-track.py` derives the Kubernetes target from the
selected root entry. With its exact pinned images already available in Docker:

```sh
python3 scripts/package-kubernetes-track.py \
  --manifest distribution/tracks.json --track developer-preview \
  --output /tmp/kubernetes-target.json
```

The generator verifies every pinned OCI manifest's digest and size, the selected
Linux AMD64 image configuration, and its local repository digest. Studio and
Agent image source labels must match their selected System commits. Dependency
image labels may describe packaging recipes, so those labels do not replace the
root's upstream component identity.

The Agent's `application_revision` and `native_deployment_id` come from its
verified native package inside the exact image. The owning package verifier checks the source inventory,
compiled graph, SDK, and executable before the revision is accepted. The
generator creates only owned, stopped containers to copy this package and
removes them before writing metadata. It does not pull, build, run, sign, or
publish images. Missing images or failed verification hold generation.

The cloud installer requires both verified Agent identities before provisioning
from a selected track and carries them into the effective Agent configuration.
Missing or malformed identities hold the install; existing installed status
remains readable. Other components cannot declare Agent package identities.

All component versions, source commits, and image references are copied from the
root. The generated metadata and its printed digest/size are inputs to the
existing authorized publisher; this command neither changes the track nor
establishes runtime qualification.

A target must cover every image configured by its installation adapter. The
hosted Dashboard's five-image target does not cover the full cloud installer's
component, dependency, bridge, and AX image set; that installer continues to
hold until a complete matching target is available.

## Track contract

`distribution/tracks.json` is the versioned release catalog template for the whole
installation. It contains `general-release`, `early-release`, and
`developer-preview`. General release is the default. The operator-enabled Foundry
controller automatically advances published builds through Early release and
General release using the SRE publisher; the Releases workspace observes that
policy without adding an approval gate. Track selection belongs to the installation; all of its users share the same software and boolean
feature defaults. There are no component or per-user flag overrides in this
contract.

The catalog keeps instance-owned locations out of reusable source. Its only
placeholders are `${SYSTEM_ARTIFACT_BUCKET}`, `${SYSTEM_PROJECT_ID}`, and
`${SYSTEM_INSTANCE_ID}`. The operator supplies the exact existing artifact
bucket, cloud project, and instance identity; these values are not display-name
renames. Resolution preserves the artifact filenames, SHA-256 hashes, and sizes.
Missing or invalid values and unknown placeholders fail before publication.

Release automation resolves the template before validation and signing. It
converts resolved proposals back to the same placeholders before creating a
source PR. Signed manifests and downloaded artifact metadata are verified as
published; they are never expanded or rewritten. Source-template resolution
therefore cannot make a differently named object exist or change its digest.

Each entry binds component versions, source commits, immutable artifact URIs,
digests, sizes, and supported deployment targets. Target-specific metadata is
checked against those pins. A missing target holds installation or update;
another platform's artifacts are never substituted. Dependencies required by
only one target are listed in that target's component set.

Standalone target metadata retains its native schema 3 and dedicated
signing authority, pinned in `distribution/native/standalone-release-public-key.pem`.
Verification checks the signed native component inventory against the track;
it does not reinterpret native archives as container images.

The SHA-256 of an entry's compact, recursively key-sorted JSON is its
`manifest_digest`. Another track's update does not change that digest. An entry
generation prevents replay within the track; it does not authorize a software
or database downgrade. Selecting an older track retains the installed version
until a compatible forward selection is available.

## Installation and status

Studio's **Releases → System tracks** compares the published entries and shows
automatic promotion progress and blockers through a dedicated read-only Releases
connection. It reports the installed release separately from the selected or
published track. Access requires the existing installation-administrator identity
binding; a project-administrator role alone is insufficient. Configure the
private reader as described in
[Managed Releases](../apps/studio/docs/managed-releases.md#review-and-track-visibility).
Selecting a project affects **Changes**, not the System track catalog. Updating
this installation remains an **Updates** operation.

Use `system update --track general-release`, `early-release`, or
`developer-preview` to select a track. Studio Updates exposes the same choices.
An installation protected by private operator policy accepts only general
release. Its management API and native updater reject non-general selections
before changing desired state or applying an update. The protected identity is
not part of the reusable catalog. The tenant manager reads the private
`TENANT_GENERAL_RELEASE_ONLY_IDS_JSON` policy; protected native hosts set
`general_release_only: true` in root-owned `host.json` and select
`initial_track: "general-release"`. Retained hosts must already have a verified
signed general-release receipt. Policy enrollment does not reclassify or
force-downgrade a preview installation. Direct versions, component pins,
independent reader upgrades, and alternate host-config paths cannot bypass the
policy; recovery accepts only a verified general-release receipt.

Native, Docker, and cloud adapters retain their existing service, state, and
credential ownership. Their background reconciliation does not require an
open Studio browser. Explicit manual, nightly, and paused policies survive
migration. Existing component pins hold track adoption until explicitly
migrated.

Managed native VMs select general release on their first boot unless an
explicit initial track and exact candidate digest were persisted before
provisioning. Ordinary tenant creation retains the general-release default.
Production release tests use the existing Kubernetes adapter and persist the
same explicit initial track and candidate digest before creating their namespaces. The controller
preflights a full `local-linux-x86_64` native target and freezes its entry digest
before creating infrastructure. The verified reader stages that
exact catalog and publishes its feature defaults before any service starts;
the baked image is only a bootstrap source. Missing or incompatible targets
hold installation. Studio's separate build environment keeps its existing
bootstrap path. Retained installations keep their selected track and policy.

`system tracks validate distribution/tracks.json` checks the source contract.
`system tracks resolve distribution/tracks.json general-release TARGET` shows
the exact entry and digest without installing anything. Runtime reports
distinguish the requested track from the installed track and include the
installed digest and component versions.

The updater verifies the signed `tracks.json` from the private release store,
then verifies the selected immutable target metadata and artifacts. Cloud
installations use their existing service-account access to
`gs://<artifact-bucket>/channels/tracks.json`; private GitHub release
mirrors use the installation's existing authenticated transport. The existing
signing key and exact-payload verification remain in use. Source availability
alone is not a substitute for artifact verification. During the reader-first bridge rollout,
an installation without an explicit track can still read its existing release
source if the new signed manifest has not been published. Explicit track
selection never silently falls back.

## Docker component packaging

`docker-linux-arm64` is no longer a release target. New candidates cover the
native Mac, native Linux, Kubernetes, and standalone targets. The signed catalog
keeps the docker target already published there until the next publication omits
it; this repository does not edit that catalog. `scripts/package-docker-track.py`
still verifies that published metadata and refuses to write a new docker target.

Docker target metadata v2 retains the complete v1 distribution under
`distribution` and adds a `components` map. Each component repeats the exact
root version, source commit, and archive identity, then binds verified files or
directory trees inside physical images. File bindings include paths, hashes,
lengths, and modes. Tree bindings include a deterministic digest, file count,
and expanded byte count without expanding the metadata limit. An image's
assembly source commit remains separate from its components' source commits.
Several components can share an aggregate image without sharing a version.
The embedded Studio and Agent application records must name the same source
commits as the selected root components; their execution profiles remain intact.

The metadata binds the root manifest, the existing distribution, a placement map,
and immutable component archives. Verification checks every image identity,
declared file bytes, and inspection containers, then removes those containers.
It does not build, pull, publish, or change an installation. New releases do not
generate this target.

The placement input maps component IDs to image keys and relative paths, for
example `{"signals":[{"image":"local/core/signals","paths":{"bin/signals":"usr/local/bin/signals"}}]}`.
Large packages use `{"clickstack":[{"image":"local/core/signals","tree":{"archiveRoot":".","imageRoot":"app"}}]}`.
The archive root `.` means the whole archive; other roots are canonical relative
paths. The producer streams every image tree entry from a stopped container,
rejects links and special files, and compares its complete inventory with the
archive. Tree digests hash sorted compact UTF-8 JSON mapping relative paths to
file `{kind,mode,sha256,bytes}` or directory `{kind,mode}` records. Missing parent
directories normalize to mode 0755; the placement root itself is excluded.
Each placement names either files or one tree. A component may bind its complete
tree and a separate live executable, provided their image paths do not overlap
any claimed files or directories.
Published metadata copied component versions from the root. The legacy
distribution version continues to identify its existing bundle files. The
command that wrote a new file from `--placements`, `--manifest`, `--distribution`,
and `--archives` now refuses.

New readers retain v1 support. Deploy the new reader through existing update
paths before publishing v2 metadata; old readers cannot consume v2. V2 uses the
target manifest digest for its private installation cache and compares that
digest before applying the flag-only fast path, so an aggregate image change is
installed even when all logical component archives remain unchanged. Resources,
application configuration, full service composition, and persistent data retain
their existing installation paths and ownership.

Fresh native installations resolve General release by default, or the explicitly
selected track, before staging service archives. The signed entry determines the
initial versions and flag defaults, and a retry retains that same entry. An
ordinary restart or reinstall retains the installed selection; explicit historical
release versions remain available for reader migration. The installer CLI may be
newer than the selected System helper without replacing that service component.

## Existing native reader migration

For an existing installation whose reader cannot accept a newer service topology,
use the current verified installer CLI to upgrade the reader first:

```sh
system update --install-reader --version READER_RELEASE --state-dir EXISTING_NATIVE_STATE
```

On managed Linux, retain `--host-config /etc/system/host.json` instead of the
portable state argument. Use `--expected-source-commit COMMIT` when the release
procedure supplies an expected helper source commit. The CLI verifies the signed
release and helper archive through the existing transport and trust key, then
replaces only the managed reader entrypoint. It does not apply the release's
service catalog, alter component pins, select a track, or change flag defaults.
Run this command from the verified new installer; an archived older binary does
not acquire new command syntax. Use the installation-owned launcher returned by
the command for subsequent manual native lifecycle operations; the automatic
poller is registered to that same verified reader.

The reader receipt retains its signed provenance independently of the installed
components. Ordinary starts, process restarts, and cache cleanup retain the newer
reader. `system update --status` reports that reader separately from installed
component versions. Retry the same command after an interrupted reader activation;
its journal prevents a competing reader operation or application update from
replacing the unfinished operation. Existing pause and manual-update settings are
preserved, so installing a reader alone does not resume automatic updates.

## Feature defaults

Flags are namespaced boolean values in the selected entry. Runtime consumers
recognize an explicit set of supported keys; unknown flags remain disabled.
Studio reads the installed snapshot for each request and returns permitted
effective values to authenticated clients. The initial `studio.release-details`
flag controls optional artifact-digest diagnostics and is enabled in
developer preview. Basic update status, the installed manifest digest, and
effective feature values remain available on every track.

Container controllers project the installed snapshot through
`SYSTEM_RELEASE_SNAPSHOT_FILE`; native installations use the updater status
inbox. The snapshot contains the installed track, release ID, digest, component
versions, artifact digests, target, and feature values. A flag-only update
refreshes this snapshot without rebuilding components or restarting services
that support live configuration reads.

Studio's existing `/health` response identifies the installed entry with
`x-system-release-digest` and `x-system-release-track`. When that installed
configuration is valid, it also reports `x-system-health-instance` (a new UUID
for each server instance), `x-system-health-observed-at` (Unix seconds), and
`x-system-http-requests` and `x-system-http-server-errors` counters. The
counters include completed HTTP responses except `/health`, `/healthz`,
`/readyz` and `/version`;
server errors are responses with a 5xx status. They contain no request paths,
user identifiers, or payloads and do not send data to another service.

A release that leaves Studio's own artifact unchanged keeps the same process,
so the counters accumulate per installed digest: the first sample that reports
a different digest restarts them, keeping only the responses served since the
previous sample. An error the previous digest already reported cannot fail the
new one, and an error the previous digest never reported counts against the
new one.

Collectors compare counters only for the same process and installed entry.
A process change, counter reset, missing sample, or changed entry starts a new
observation window. Successful probes establish availability separately;
probing the service does not manufacture application traffic.

## Publication and promotion

Publish the finished service artifact directly to R2, starting with Linux x86_64.
The trusted Foundry publisher applies a signed point identifying the service,
target, exact artifact, and target descriptor it replaces. The other service selections, runtime
pins, and tracks keep their current values. A stale descriptor must be rebuilt
against the current target using the already uploaded artifact.

The publisher advances the signed public channel before target and runtime
qualification. The existing qualification evidence contract is separate from
publication. Publish compatible readers before introducing a catalog that has
per-runtime revisions.

Foundry's operator-enabled managed controller uses the SRE `promote-track.py`
publisher to advance already published entries through Early release and General
release. It preserves each destination's feature defaults and uses the existing
signed snapshots, conditional channel writes, and readback. Its progress record
describes publication attempts, not qualification cohorts.

The separately invoked SRE `publish-tracks.py` qualification procedure signs the
accepted System manifest or an exact derived qualification snapshot. Its `cycle`
command retains frozen source and destination entries, observations, enrolled
test tenants, and publication receipts in the existing GCS control store. That
procedure ends after early-release qualification and verified test-tenant
cleanup; `cycle` does not derive or publish a general-release promotion. The
qualification sections below describe that procedure.

### Completion and candidate identity

A release is complete only when its exact candidate covers all four supported
targets, passes developer-preview production testing, advances to early release,
passes early production testing, and its release-owned test tenants are deleted.
Artifact publication, a green deployment, and configuration verification alone
are intermediate results. General release remains unchanged throughout.

Freeze application revisions, artifact digests, target metadata, and track
feature defaults once. Retain published artifacts whose inputs remain valid and
build only missing or incompatible packages. Tooling changes alone do not require
rebuilding the application. Verify every target through the existing packaging
and configuration checks; never substitute another target, relabel an old
artifact, or discard a required target to make the candidate pass.

Before observation, the protected workflow verifies signed artifact metadata
and resolves the exact configuration through the System reader. It runs the
Studio feature-default test with that payload, track, and digest, requiring one
successful test. The signed configuration receipt records
`artifact-integrity`, `configuration-validation`, and `feature-defaults`.
Those checks execute no downloaded application binaries and do not replace
public-URL testing. Early-release defaults are tested against the exact
destination entry; promotion preserves artifact digests even when the entry
hash changes because its track metadata or flags differ.

### Production tenant sequence

Use only explicitly enrolled, disposable production test tenants. Record the
workflow run, release and stage digests, tenant IDs, operation IDs, and public
URLs in the existing rollout record. Persist enrollment and initial selection
before provisioning. Retries resume those identities and operations rather than
creating duplicate tenants. Test tenants expire after two hours.

1. Create one tenant on general release and seed a small test workspace. Switch
   it to the frozen developer-preview candidate. Confirm its actual installed
   digest, artifact versions, and effective flags before running the smoke.
2. At its public URL, sign in through normal tenant authentication with an
   isolated test identity. Test thread creation and persistence, one bounded
   agent/OpenShell operation, preview access, and expected authorization denials.
   Do not enable a production authentication bypass.
3. Confirm fresh healthy activity from the enrolled preview tenant. Require
   successful non-health traffic and no unexpected browser exceptions, failed
   first-party resources, server errors, crashes, or restarts.
4. Promote the same artifact digests through the protected proposal, signing,
   and verification flow to early release. Preserve and test early-release
   feature defaults.
5. Create two fresh ephemeral production tenants directly on the exact early
   candidate. Repeat the public-URL checks, verify tenant isolation, and confirm
   fresh healthy activity from both tenants.
6. Preserve the qualification and cleanup evidence, delete the release-owned
   tenants through the existing deletion flow, and verify completion. Record
   successful early qualification and cleanup as release completion. Stop;
   general promotion requires a separate explicit decision.

The protected stable installation is never a test tenant. Supply its identity
through private operator configuration, require general release in management
and native update paths, and verify its selection before and after each stage.
Changed shared dependencies must be isolated or routed only to the test cohort;
testing cannot replace services used by the stable installation.

### Dependency-preparation qualification

Candidates that change automatic dependency preparation use the existing public
smoke with the private `dependency_preparation` configuration. When
`dependency_images` contains `dependency-preparation`, the production test runner
requires this configuration; it cannot silently skip the preparation proof.
The owning interfaces are
[`preparation_controller` and `cold_preparation_ready`](../scripts/release_production_tests.py)
and the [public browser smoke](../scripts/release-public-smoke.mjs).

The private object has exactly two fields:

- `fixtures`: an object containing `platform` (`linux/arm64` or `linux/amd64`),
  `timeout_seconds` (an integer from 60 through 1800), and `fixtures`, an array of
  exactly two repository descriptors. Each descriptor contains `provider`
  (`github` or `our_git`, one of each), `repository` (`owner/name`), `branch`, and
  `revision` (the exact 40-character commit). Both repositories contain the
  [qualification source fixture](../packages/dependency-preparation/fixtures/qualification/README.md)
  at their root, including its lockfiles, toolchain pins, and `.gitignore`.
- `controller`: an object containing `script` (the absolute path to the pinned
  SRE `managed-releases/tenant_service.py`), `sha256` (that script's exact digest),
  and `config` (the absolute path to its private runtime configuration). Keep its
  sibling SRE modules available. That runtime configuration supplies the explicit
  Kubernetes context and kubeconfig, worker/runtime pins, and a `namespaces`
  allowlist equal to the enrolled stage's provisioned `team_namespace` values.
  Qualification rejects `discover_tenants: true` and any unrelated namespace.
  The preview stage names one namespace; the early stage names both fresh test
  tenants. Keep repository authorization and controller credentials outside Git.

The browser selects each repository through normal project Source settings and
requests a new Delivery thread through the installed agent's accepted
`create_thread` flow. It requires runtime-recorded validation of
`python3 qualification.py --phase cold --platform <platform>` against the pinned,
clean source revision. A cold thread must use the standard image and report
ordinary installation. The runner starts its preparation controller only after
both source fixtures have successful cold receipts in every browser in the stage.
This prevents background builds from turning the cold observation into reuse;
no other controller should dispatch jobs for these isolated test namespaces.

The browser then waits for successful Python, Node, Rust, and Go preparations on
the selected platform and requests a second fresh thread for the corresponding
`--phase warm` command. Warm proof must bind the runtime validation generation to
the standard image and successful artifact receipts. The fixture verifies native
Python wheel reuse, offline npm installation with a checkout-local installation
script, Rust compiler-cache hits over its Unix socket, and Go compiled-package
reuse. Customer repositories need no preparation recipe or application Releases
enrollment.

Signed browser evidence retains `observed.dependency_preparation`, containing
`platform` and `fixtures`. Each entry records the source descriptor and selected
binding, project, cold and warm thread/delegation identities, runtime validation
operation and command, clean source revisions, start-image provenance, fixture
metrics, and preparation results. The private
`dependency-preparation-cold.json` checkpoint also binds its release, tenant, and
manifest digest before the controller starts. A successful smoke includes the
`dependency-preparation` check in its existing receipt.

The smoke requires lower warm `startup_to_passing_test_ms` and lower measured
Python, Rust, and Go install/test times. Startup timing begins before the thread
creation request and ends at runtime-recorded validation completion; cold
`source_to_passing_test_ms` also includes Source selection. Fixture `elapsed_ms`
measures each install/test operation, while `disk_bytes` counts allocated file
blocks without counting hardlinks twice. Receipt `artifact_bytes` measures staged
artifact sizes and restoration `bytes` measures expanded files; neither claims a
separately measured network transfer. Local direct-container fixture results
support compiler/cache correctness but do not replace these Delivery timings or
hosted public-URL evidence. Qualify Linux ARM64 locally before the existing
Linux AMD64 developer-preview upgrade and fresh early-release tenant sequence.

The runner stops its scoped controller on success or failure. Fixture projects,
threads, and their owned worker resources remain under the release-owned tenant
cleanup path; preserve its receipts and verify deletion through the existing
workflow. Preparation qualification does not add a promotion bypass: completion
still ends after qualified early release and verified cleanup, with general
promotion a separate decision.

### Durable test operations

The SRE publisher extends the existing candidate record rather than creating a
second release controller. A schema-3 record retains a `production_test` object
with its workflow run, stage deadlines, enrollments, observations, signed
public smoke, and ordinary verified cleanup receipts. The preview stage binds the frozen source
entry digest; the early stage binds the destination entry digest.

The workflow uses these existing publisher entrypoints with private payloads:

```sh
python3 "$SRE_CHECKOUT/scripts/publish-tracks.py" enroll-tests --digest "$RELEASE_DIGEST" --payload enrollment.json
python3 "$SRE_CHECKOUT/scripts/publish-tracks.py" bind-tests --digest "$RELEASE_DIGEST" --payload installations.json
python3 "$SRE_CHECKOUT/scripts/publish-tracks.py" public-smoke --digest "$RELEASE_DIGEST" --envelope public-smoke.json --public-key KEY.pem
python3 "$SRE_CHECKOUT/scripts/publish-tracks.py" complete-cleanup --digest "$RELEASE_DIGEST" --payload cleanup.json
```

`RELEASE_DIGEST` is the frozen destination record identity. Enroll before creating
infrastructure, then bind the returned operation and runtime identities. Submit
signed public smoke only after the real public-URL checks. Complete cleanup only
after all enrolled tenants are verified deleted. Cleanup reads existing deletion
results before issuing a delete, and preserves ownership and absence evidence
without an additional signing operation. A successful record moves
through `qualifying`, `qualified`, `promoted`, `early_qualifying`, and
`early_qualified` to `release_complete`. Cleanup after failure records
`failed_cleaned` and never qualifies the release.

### Qualification evidence and recovery

Extend the existing canary receipt with the workflow run, enrolled tenant and
installation identity, instance identity, public URL, installed track digest,
artifact versions, feature flags, and test interval. A success flag without
those bindings does not qualify a release. Retain a verifiable reference and
hash for supporting evidence; keep credentials and raw private diagnostics out
of the repository and public release records.

The hosted runtime collector writes complete snapshots to
`runtime-status/release-tracks.json`. Qualification uses only the explicitly
enrolled stage cohort, together with cloud logs scoped to the candidate and test
interval. Unrelated tenant traffic cannot substitute for its tests. Check actual
installed track and digest, versions, flags, readiness, and process-specific HTTP
counters. Missing, stale, failed, or empty cohort reports hold advancement.
Qualification never bridges a report gap longer than 90 seconds.

A failed public smoke, unexpected error, restart, population change, counter
regression, or digest mismatch stops advancement and starts no successful window.
Preserve diagnostics, fix forward, and rerun the affected stage with a fresh
healthy observation interval. Do not force a downgrade or waive the failure.
The scheduled workflow resumes durable records after an interruption; expiry
uses the same ownership-checked deletion flow. Delete only tenants enrolled to
that release, and require completed deletion evidence before marking it complete.

New candidates add no elapsed-time delay after successful qualification. Set
`SYSTEM_RELEASE_PREVIEW_SECONDS` or `SYSTEM_RELEASE_EARLY_SECONDS` explicitly
when an observation interval is required. Existing candidates retain their
frozen policy through retries. Incomplete observations are persisted for the
next scheduled attempt. Ordinary
local/self-hosted installations gain no cloud credentials or mandatory reporter.

The workflow reuses `OSS_CI_APP_ID` and `OSS_CI_APP_PRIVATE_KEY` only for
read-only contents access to the private `oss-sre` tooling checkout. The shared
CI app does not need write permissions. The public R2 mirror reads release
assets from `gethamster/oss-system` with the workflow token's contents read
permission.

Proposal and publication operations require a separate app configured as
`SYSTEM_RELEASE_APP_ID` and `SYSTEM_RELEASE_APP_PRIVATE_KEY`. Its installation
is limited to `oss-system`, with contents and pull-request write permissions and
read access to Actions, Checks, and Commit statuses to verify integration runs
and the remaining checks. This allows unattended
pull-request checks on automated proposals. Pull requests opened, synchronized,
or reopened with the built-in workflow token require human approval before
those workflows run. Missing dedicated app
credentials or permissions stop mutating operations before source writes. The
workflow never changes app installation permissions or bypasses required checks.

Creating a proposal does not enable GitHub auto-merge. Each scheduled retry
reuses its existing pull request and verifies the exact head's completed
`.github/workflows/check.yml` run, including successful `system`, `studio`, and
`agent` jobs and no pending or unsuccessful checks. If main has advanced beyond
the proposal, automation requests GitHub's normal guarded branch update and
waits for integration on the new head. It rechecks head and main immediately
before a normal merge with `--match-head-commit`.

GitHub's merge API cannot atomically guard the base SHA. Before signing or
publishing, the next cycle therefore also requires successful integration of
the exact accepted main commit. Missing, pending, or failed main integration
holds publication. Preflight remains exempt because it does not publish.

Configure the workflow's existing Google identity through repository variables
`SYSTEM_RELEASE_WORKLOAD_IDENTITY_PROVIDER` and
`SYSTEM_RELEASE_SERVICE_ACCOUNT`. Set `SYSTEM_KATA_RESOURCE_PROFILE` to the
`sandbox.resource_profile` in the signed native target. Keep credentials out of
the manifest and repository variables. Repository checks
and release authorization remain required; workflow dispatch alone cannot
authorize an unsigned artifact or bypass protected source integration.

Both component-event handling and promotion authenticate to Google Cloud:
component events and target metadata can reside in the private artifact store.
An explicit component event uses its immutable
`releases/component-events/<sha256>.json` object, with size, generation, digest,
and signature verification before a proposal is created.

The SRE publication cycle writes and reads back the signed private GCS channel.
System automation reports that outcome without creating a public GitHub release
or changing repository visibility. Repositories and artifacts remain private;
this workflow makes no licensing decision.

After qualified GCS publication, automation mirrors the exact verified catalog
to the public `oss-downloads` R2 bucket at `https://dl.tryhamster.dev`. It first
copies each track's downloadable target manifests and component artifacts to
`releases/<release_id>/<original-file-name>`, which `install.sh` reads. Every
asset of a `gethamster/oss-system` or `gethamster/system` GitHub release is
also copied to `releases/<release tag>/<original-file-name>`, the path the CLI
reads in place of that GitHub URL. For each Mac target, the mirror reads the
signed update manifest pinned by the track, checks it against that pin, and
copies the native catalog and every archive the manifest names to their
release-tag paths too. Archives land before the JSON that names them. The
mirror then writes the public verification key under `keys/` and `install.sh`,
and finally
`channels/tracks.json` followed by `channels/tracks.json.sig`, so the public
channel never references a missing artifact. Release objects are create-only;
channel metadata and `install.sh` have short cache lifetimes. The mirror never
signs, selects, or promotes a track: an R2 failure fails the post-publication
mirror step but cannot cause a GitHub-triggered promotion.

The same workflow also has a mirror-only path. It reads the already signed
`channels/tracks.json` from the private artifact bucket, verifies that exact
object, and publishes the objects it references. Its only GCS operations are
`gcloud storage cat` for the channel and `gcloud storage cp` from an object to
a local file. It does not run reconcile, create a proposal, or write to GCS.
Dispatch **Release tracks** manually with **Mirror only** set to true, or let
its `*/15 * * * *` schedule run. That schedule does not consult
`SYSTEM_RELEASE_AUTOMATION_ENABLED`. It uses this same
`.github/workflows/release-tracks.yml` file, so the existing workload-identity
provider and service account continue to match a trust condition pinned to this
workflow filename. No IAM change is required for the mirror schedule.

The protected workflow reads the JSON GCP Secret Manager secret
`oss-r2-dl-writer` in project `oss-foundry`. It must contain exactly
`account_id`, `access_key_id`, `secret_access_key`, `bucket`, and `endpoint`.
The required public identifiers are account ID
`c4f45ee61843660e3099d69196a2c1c6`, bucket `oss-downloads`, and endpoint
`https://c4f45ee61843660e3099d69196a2c1c6.r2.cloudflarestorage.com`; the mirror
rejects a secret that names another destination.
The existing Workload Identity service account
`system-release-automation@oss-foundry.iam.gserviceaccount.com` needs
`secretmanager.versions.access` on that secret; the secret's R2 credentials need
object read/write permission for the configured bucket. GitHub release assets,
including catalog URLs that still name the retired `gethamster/system`
repository, are read from `gethamster/oss-system` with the workflow token. The
mirror does not create an app token for that retired repository.

Users can install the exact bootstrap for the selected track with:

```sh
curl -fsSL https://tryhamster.dev/install.sh | sh
curl -fsSL https://tryhamster.dev/install.sh | SYSTEM_TRACK=early-release sh
```

`distribution/install.sh` defaults to `general-release` (override with
`SYSTEM_TRACK` or `--track`) and installs under `~/.local` (override with
`SYSTEM_PREFIX` or `--prefix`), verifies the catalog signature with the embedded public key, and
downloads only the signed bootstrap for the detected `darwin-arm64`,
`linux-amd64`, or `linux-arm64` platform. A missing build fails rather than
substituting another platform.

After qualified GCS publication, a private-only GitHub mirror also carries the
same verified payload for authenticated portable clients. The mirror is an
immutable GitHub release. It does not replace the binary release's Latest
designation and it does not promote a track. Promotion stays on the qualified
GCS publication cycle.

The mirror tag is `tracks-<source-commit>` when that release is absent or its
verified manifest is byte-identical or digest-equal to the accepted manifest.
A different manifest already stored at that tag is left unchanged. Publication
then uses `tracks-<source-commit>-<manifest-digest>`, where the suffix is the
first 12 hexadecimal characters of the canonical manifest digest (sha256 of
the verified payload's sorted compact JSON). A later retry of that same
manifest reuses the digest-tagged release instead of creating another one.
Mirror publication refuses a public repository and verifies the downloaded
signed payload before reporting success.

Manual workflow dispatch defaults to `validate_only=true`. That preflight uses
the built-in read-only System token, shared CI app's read-only SRE token, and
existing Google identity to sign the accepted source into a temporary envelope,
verify it, and fetch and validate its target metadata. It does not publish a
channel, create a proposal, enroll a canary, or request the dedicated write token.
Use it to verify private access and signing before the reader-first rollout
permits new-format publication.

Scheduled promotion remains disabled unless
`SYSTEM_RELEASE_AUTOMATION_ENABLED=true`. The five-minute schedule is the only
schedule subject to that flag. After the supported readers and hosted
telemetry collector are installed, an explicitly non-validation dispatch or the
enabled schedule can perform the normal cycle. Missing configuration or public
smoke evidence, an unenrolled population, or incomplete cleanup holds the release.
The existing workflow owns this sequence; no separate scheduler is needed.
Setting **Mirror only** skips that cycle even when validation is disabled.

The checked-in manifest is the current source of component and target versions.
Introducing a target requires its exact immutable metadata and artifacts before
it can be selected. Installation and update checks remain adapter-specific;
missing artifacts or an incompatible forward update hold the installation.

Metadata coverage alone does not establish runtime health. A new release's four
targets need artifact and configuration verification; live public-URL qualification uses the
production tenant profile and the enrolled cohorts above. A release remains
incomplete until early qualification and verified cleanup succeed.

The optional `SYSTEM_RELEASE_TENANT_SETUP` repository secret supplies the current
cohort's per-tenant Knowledge storage and Vertex/broker setup without replacing
`SYSTEM_RELEASE_TEST_CONFIG` or exporting its test identities. The workflow
requires the exact release ID, workflow run, all three derived test tenant IDs,
and an unexpired cohort before merging this private setup. Use the
`release_tenant_setup.py` schema; credentials stay in the private workflow file.

The publication worker can select the public R2 origin with the operator variable
`SYSTEM_RELEASE_ORIGIN=https://dl.tryhamster.dev`. Set `SYSTEM_R2_SECRET_PROJECT`
and `SYSTEM_R2_SECRET_NAME` to the dedicated writer's Secret Manager reference;
credential bytes are resolved only inside the publisher process. The workflow
installs the pinned storage client and gives multipart uploads a private journal.
Private qualification evidence and mutation locks keep their configured GCS
locations. The native catalog producer also accepts this origin through
`SYSTEM_RELEASE_ORIGIN` or `--release-origin`. It relocates verified historical
artifact locations under the public release prefix while preserving their
hashes, byte lengths, versions, and source identities. Copy and verify every
referenced object before publishing the new signed metadata; generation alone
does not publish or promote a track. Enable this origin only after the signed public readers and retained
objects have passed cutover verification; the setting does not select or promote
a release track.

For a retained managed Zitadel build, `scripts/managed-component.py` imports the
verified archive with `--component zitadel --system-source /path/to/system
--identity-version VERSION` and the usual plan, receipt, artifact, and output
arguments. The System checkout must be clean at the plan's `systemCommit`.
Assembly adds its identity runtime helpers and provenance to the measured
loopback-only binary; it does not compile Zitadel again.
