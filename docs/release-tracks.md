# Release tracks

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
`developer-preview`. General release is the default. Track selection belongs
to the installation; all of its users share the same software and boolean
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

Use `system update --track general-release`, `early-release`, or
`developer-preview` to select a track. Studio Updates exposes the same choices.
Native, Docker, and cloud adapters retain their existing service, state, and
credential ownership. Their background reconciliation does not require an
open Studio browser. Explicit manual, nightly, and paused policies survive
migration. Existing component pins hold track adoption until explicitly
migrated.

Managed native VMs explicitly select general release on their first boot. The
controller preflights a full `local-linux-x86_64` native target and freezes its
entry digest before creating infrastructure. The verified reader stages that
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

`scripts/package-docker-track.py` generates this metadata from the root manifest,
existing distribution, placement map, and immutable component archives. It checks
every image identity before creating temporary stopped inspection containers,
verifies all declared file bytes, and removes its inspection containers. It does
not build, pull, publish, or change an installation. The owning publisher must
still qualify and sign the generated target through the normal release flow.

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
Pass it with `--placements`, the root policy with `--manifest`, the existing full
distribution with `--distribution`, and its immutable archives with `--archives`.
`--output` must name a new file. Component versions are copied from the root;
the legacy distribution version continues to identify its existing bundle files.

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

The migration generator requires Python 3.11 or newer.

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

Where the installed helper's service consumers remain compatible, an existing
Mac installation can also receive a helper-only update through the
schema-1 signed native release format before it reads track metadata. Prepare
that release with `scripts/native-reader-bridge.py`, using the verified installed
release's envelope and catalog plus the new helper's owning build receipt. The
generator preserves other component pins, private configuration references,
authored-agent identity, and data paths. Use the independent reader command above
when moving across service retirement; the older reader must not be asked to
apply the new service topology before its own upgrade. The generator writes an unsigned payload
for the existing release authority to verify and sign; it does not publish or
install anything. When using the component builder's `build.json`, supply its
owning source checkout through `--helper-source` to verify the recorded source tree.

Publish this migration artifact as a **prerelease**, without changing GitHub's
Latest release or publishing a new standalone CLI, installer metadata, or fresh
installation entrypoint. Native default discovery excludes prereleases;
`make_latest=false` alone is insufficient because native discovery has its own
release selection. The bridge is an explicit update for an existing installation,
not the default full-system release.

After the old reader's update path and the new reader's installed-state path
have passed qualification, the installation owner can select the exact bridge:

```sh
system update --plan --version BRIDGE_RELEASE --state-dir EXISTING_NATIVE_STATE
system update --version BRIDGE_RELEASE --state-dir EXISTING_NATIVE_STATE
system update --status --state-dir EXISTING_NATIVE_STATE
```

Retain the installation's `--scope standalone` when applicable. An authenticated
offline mirror can add `--release-dir ABSOLUTE_MIRROR`; it must contain the same
signed release and immutable artifacts. Existing pause, manual-update, and pin
choices remain in force. The qualification must show that only the helper and
its affected service change, and that the new reader accepts the resulting
historical installed state. It must not bypass an authored-owner migration or
weaken the identity requirements of a fresh installation.

Publish the new fresh installer and the complete identity-capable native catalog
together only after that combination is qualified. Do not advertise the bridge
as a fresh-install target or use its presence as proof that every installation
has adopted the new reader. Reader inventory and successful migration receipts
remain prerequisites for publishing formats those installations cannot yet read.

Managed Linux hosts with the older native reader use their existing GCS update
transport. The same generator accepts the verified `linux-x86_64` schema-1
baseline and a Linux helper receipt. It preserves the complete catalog, every
other component pin, the authored owner, and the existing image pin. Its unsigned
`manifest.payload.json` is signed through the existing System release authority
and published at `releases/BRIDGE_RELEASE/manifest.json` with its catalog and
helper archive. Do not change the shared `channels/stable.json` or
`channels/candidate.json`, rebuild a VM image, or add credentials for this step.

The existing host's administrator uses the explicit release path, first reviewing
the plan and then applying the approved migration:

```sh
sudo system update --plan --version BRIDGE_RELEASE --host-config /etc/system/host.json
sudo system update --version BRIDGE_RELEASE --host-config /etc/system/host.json
sudo system update --status --host-config /etc/system/host.json
```

This path uses the host's existing attached identity and signature trust. Pins
still require explicit migration. A new VM bootstrap containing the new reader
does not update an existing host, and a non-GCE Linux installation must have its
actual supported transport established rather than receive invented credentials.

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
cumulative `x-system-http-requests` and `x-system-http-server-errors` counters.
The counters include completed HTTP responses except `/health` and `/healthz`;
server errors are responses with a 5xx status. They contain no request paths,
user identifiers, or payloads and do not send data to another service.

Collectors compare counters only for the same process and installed entry.
A process change, counter reset, missing sample, or changed entry starts a new
observation window. Successful probes establish availability separately;
probing the service does not manufacture application traffic.

## Publication and promotion

The Release tracks workflow runs trusted `main` code. A component publisher
submits a signed event naming its previous component digest, immutable new
release, and regenerated target metadata. The workflow verifies the event and
proposes only the developer-preview update through a protected pull request.
Duplicate events reuse the current selection; stale conflicting events fail.
Unchanged component artifacts are retained.

Verified native candidate publication emits these events automatically through
the SRE publisher. Its bounded `channels/component-events.json` outbox points
to immutable signed event objects; the System workflow consumes it with
read-only artifact access. Missing source-ancestry evidence or incomplete
target coverage holds integration without discarding the published candidate.
The source checkout can be inferred from an in-checkout artifact directory or
supplied through the trusted publisher's `SYSTEM_COMPONENT_SOURCE_REPO` setting.

The SRE `publish-tracks.py` tool signs only the accepted System manifest or an
exact derived qualification snapshot. Its `cycle` command retains the frozen
source and destination entries, observations, and publication receipts in the
existing GCS control store. It proposes early release after five minutes of
healthy actual developer-preview usage and general release after thirty minutes
of healthy actual early-release usage. There is no dedicated canary pool or
manual browser-attestation gate.

The existing hosted runtime collector writes complete population snapshots to
`runtime-status/release-tracks.json`. Qualification checks actual installed
track/digest, versions, flags, service readiness, and process-specific HTTP error
counters. Missing, stale, failed, or empty populations hold; errors, restarts,
changes in population, and counter regressions restart the health window.
Ordinary local/self-hosted installations gain no cloud credentials or mandatory
reporter, and Studio remains its own build environment.

The scheduled workflow can take 32 observations one minute apart, enough to
complete the default thirty-minute window within one run. Configuration smokes
do not consume that observation budget. Current, blocked, or proposal states
exit promptly; a blocked observation is persisted before the next scheduled
attempt. Qualification never bridges a report gap longer than 90 seconds.

Before observing a frozen candidate, the protected workflow verifies signed
artifact metadata and resolves its exact configuration through the real System
reader. It runs the Studio feature-default test with that exact payload, track,
and digest, explicitly requiring one successful test. It signs the fixed
`artifact-integrity`, `configuration-validation`, and `feature-defaults` result
at `releases/tracks/<entry-digest>/smoke.json` only after those commands pass.
The test executes no downloaded application binaries, provisions no environment,
and requires no model-provider credentials. Full Mac/Docker installation flows
remain delivery verification, not a per-promotion infrastructure requirement.

`SYSTEM_RELEASE_PREVIEW_SECONDS` and `SYSTEM_RELEASE_EARLY_SECONDS` configure
the delays; defaults remain 300 and 1800 seconds. The automation CLI accepts
`--preview-seconds` and `--early-seconds`, with integer values from 1 through
86400. Each candidate retains its original delay through retries and policy
changes. Differing destination flags are tested against the exact destination
configuration before publication; users are never assigned hidden flags.

The workflow reuses `OSS_CI_APP_ID` and `OSS_CI_APP_PRIVATE_KEY` only for
read-only contents access to the private `oss-sre` tooling checkout. The shared
CI app does not need write permissions.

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

After qualified GCS publication, a private-only GitHub mirror carries the same
verified payload for authenticated portable clients. Its immutable
`tracks-<source-commit>` release does not replace the binary release's Latest
designation. Mirror publication refuses a public repository and verifies the
downloaded signed payload before reporting success.

Manual workflow dispatch defaults to `validate_only=true`. That preflight uses
the built-in read-only System token, shared CI app's read-only SRE token, and
existing Google identity to sign the accepted source into a temporary envelope,
verify it, and fetch and validate its target metadata. It does not publish a
channel, create a proposal, enroll a canary, or request the dedicated write token.
Use it to verify private access and signing before the reader-first rollout
permits new-format publication.

Scheduled publication remains disabled unless
`SYSTEM_RELEASE_AUTOMATION_ENABLED=true`. After the supported readers and hosted
telemetry collector are installed, an explicitly non-validation dispatch or the
enabled schedule can perform the normal cycle. Missing smoke evidence or actual
track populations hold promotion.

The checked-in manifest is the current source of component and target versions.
Introducing a target requires its exact immutable metadata and artifacts before
it can be selected. Installation and update checks remain adapter-specific;
missing artifacts or an incompatible forward update hold the installation.

Metadata coverage alone does not establish runtime health. Delivery remains
incomplete until real component and flag changes pass on the supported adapters;
ongoing promotion uses the credential-free configuration checks and actual
source-track population described above.
