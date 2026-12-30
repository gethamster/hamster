# Release tracks

This page is the release-track contract: the catalog, installation and status,
packaging, feature defaults, publication and the public download mirror. How
the Hamster team qualifies a release on its own hosting (test tenants, isolated
dependency cohorts, the release workflow and its credentials) is an operator
procedure for that hosting and is kept with its tooling in the team's private
operations repository.

## Generate Kubernetes target metadata

`scripts/package-kubernetes-track.py` derives the Kubernetes target from the
selected root entry. With its exact pinned images already available in Docker:

```sh
python3 scripts/package-kubernetes-track.py \
  --manifest /private/tracks.json --track developer-preview \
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

The release list is published, not kept in this repository: its current signed
form is `https://dl.tryhamster.dev/channels/tracks.json`. Take packages only from
there. `distribution/tracks.example.json` shows the form for tests and is not kept
current.

The list covers the whole installation. It contains `general-release`,
`early-release`, and `developer-preview`. General release is the default. The operator-enabled Foundry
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

`system tracks validate LIST` checks the source contract.
`system tracks resolve LIST general-release TARGET` shows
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

A separately invoked qualification procedure signs the accepted System manifest
or an exact derived qualification snapshot and qualifies it on disposable test
tenants. It ends after early-release qualification and verified test-tenant
cleanup, and does not derive or publish a general-release promotion. That
procedure belongs to the hosting operator.

After qualified publication, the public mirror (`scripts/mirror-public-releases.py`)
copies the exact verified catalog to the operator's public R2 download bucket,
served at `https://dl.tryhamster.dev`. It first
copies each track's downloadable target manifests and component artifacts to
`releases/<release_id>/<original-file-name>`. Every
asset of a `gethamster/hamster` GitHub release, or of its earlier names
`gethamster/oss-system` and `gethamster/system`, is
also copied to `releases/<release tag>/<original-file-name>`, the path the CLI
and `install.sh` read in place of that GitHub URL. For each Mac target, the mirror reads the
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

The mirror reads its destination and writer from operator settings and refuses to
start without them: `SYSTEM_R2_ACCOUNT_ID` and `SYSTEM_R2_BUCKET` name the R2
account and bucket, and `SYSTEM_R2_SECRET_PROJECT` and `SYSTEM_R2_SECRET_NAME`
name the Secret Manager secret that holds the writer. That secret is one JSON object
with exactly `account_id`, `access_key_id`, `secret_access_key`, `bucket` and
`endpoint`; the mirror rejects a secret that names another account, bucket or
endpoint than the settings. The reading identity needs
`secretmanager.versions.access` on that secret, and the R2 credentials need object
read and write on the bucket. GitHub release assets, including catalog URLs that
still name the earlier `gethamster/oss-system` or `gethamster/system` repository
names, are read from `gethamster/hamster`.

The GitHub repository was renamed from `gethamster/oss-system` to
`gethamster/hamster` on 1 December 2026. GitHub redirects the old name. Signed
tracks and the Mac release script still write `gethamster/oss-system` asset URLs,
because installed CLIs before this change accept only that name and
`gethamster/system`. Switch the release script to `gethamster/hamster` after the
installed CLIs on every track accept it.

Users can install the exact bootstrap for the selected track with:

```sh
curl -fsSL https://tryhamster.dev/install.sh | sh
curl -fsSL https://tryhamster.dev/install.sh | SYSTEM_TRACK=early-release sh
```

`distribution/install.sh` defaults to `general-release` (override with
`SYSTEM_TRACK` or `--track`) and installs under `~/.local` (override with
`SYSTEM_PREFIX` or `--prefix`), verifies the catalog signature with the embedded public key, and
downloads only the signed bootstrap for the detected `darwin-arm64` or
`linux-amd64` platform. It recognises Linux arm64, and the catalog decides: no
release track has a `linux-arm64` build today, and a missing build fails rather
than substituting another platform.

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

The checked-in manifest is the current source of component and target versions.
Introducing a target requires its exact immutable metadata and artifacts before
it can be selected. Installation and update checks remain adapter-specific;
missing artifacts or an incompatible forward update hold the installation.

Metadata coverage alone does not establish runtime health. A new release's four
targets need artifact and configuration verification; live public-URL qualification uses the
production tenant profile and the operator's enrolled test cohorts. A release remains
incomplete until early qualification and verified cleanup succeed.

The publication worker can select the public R2 origin with the operator variable
`SYSTEM_RELEASE_ORIGIN=https://dl.tryhamster.dev`. Set `SYSTEM_R2_SECRET_PROJECT`
and `SYSTEM_R2_SECRET_NAME` to the dedicated writer's Secret Manager reference;
credential bytes are resolved only inside the publisher process. The publisher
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
