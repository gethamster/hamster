# Native updates

Native installations share one update planner, signature verifier, artifact cache,
pin store, transaction journal, and rollback implementation. The macOS adapter
uses the existing user-owned native processes; the Linux tenant adapter uses
systemd. Both consume the existing native catalog for commands, dependencies,
configuration, and readiness. Application and dependency artifacts can change
independently in place. Updates never authorize a database or authored-agent
ownership migration implicitly.

## Operator commands

Run these as the installation owner on an Apple Silicon Mac. Local is the default
scope. Add `--scope standalone` for a Studio installation or `--state-dir PATH` for
an installation outside its default directory.

```sh
system update --status
system update --plan
system update
system update --plan --component studio
system update --component studio
system update --dependency postgresql
system update --pin --component studio --version RELEASE_ID
system update --unpin --component studio
system update --rollback
```

Existing installations need a signed baseline before their first update:

```sh
system update --adopt --version BASELINE_RELEASE
```

The baseline must describe the installed archives, source identities, and
platform exactly. Adoption retains the installation's scope, port offset,
configuration, credentials, and data. A mismatch holds adoption before any
service changes. Installing a distribution that includes signed update metadata
registers its baseline automatically. An older distribution without that
metadata remains usable, but cannot update until a matching signed baseline is
available.

Use `--config /private/path/system.json` when rendering an update requires an
explicit private installer input that the installation has not retained. An
update cannot invent credentials or change an existing account or authored
owner. The same private configuration requirements apply to a fresh install.

Mac update commands discover signed metadata through the selected GitHub
release. For offline operation, `--release-dir PATH` selects a release mirror
whose layout is `PATH/RELEASE_TAG/ASSET_NAME`. It must contain the same signed
metadata and checksum-matching artifacts. An offline mirror does not bypass
verification or allow a different trust key.

On a Linux tenant, run the shared commands as root. `--host-config PATH` selects
a configuration other than `/etc/system/host.json`. Its VM image supplies the
initial installer and trusted verification key. Selecting `system-helper` also
atomically replaces the root CLI from the verified artifact; host protocol
compatibility remains required.

`system update` follows the configured stable channel. `--version RELEASE_ID` selects an immutable release for planning or applying. Automatic application refuses a generation downgrade; use the compatible rollback operation to restore the previous selection. A component or dependency selector changes only that artifact and its affected services. An update that leaves Studio running keeps Studio's platform-telemetry settings, and Studio receives current ones when an update next restarts it. Incompatible global configuration changes require a complete release or an explicit migration.

Pinning saves an artifact-to-release selection; the next reconciliation applies it after verification. Other artifacts continue to follow the channel. A local CLI pin takes precedence over the dashboard's desired pin for the same artifact, until explicitly unpinned. Pins survive reboot and VM replacement. Composing releases requires matching dependency order and global configuration, intersecting schema ranges, and a consistent authored owner. An incompatible combination stays held.

A targeted Studio update changes `studioArtifact`, `studioPath`, and the Studio application manifest while retaining Agent's selected metadata. Agent updates do the converse. The embedded asset receipt is rebuilt from the selected artifact identities. Dependencies restart services whose catalog commands or environment reference the changed dependency.

A provider sign-in in progress lives only in the running Studio, which advertises it with `x-system-rollout-hold` on its local `/health`. On a Mac, an update that would restart Studio waits while that header is present and reports why, without stopping anything. Each wait lasts at most 600 seconds from the first hold it saw; an automatic or nightly update installs at the first check that finds no sign-in pending, and an update that leaves Studio running, such as a targeted Agent update, never waits. Settings shows the reason without marking the update failed: automatic and nightly updates try again on their next check, and a manual Install stays ready to install again. `system update` stops with the same reason and no new exit code; run it again after the sign-in finishes.

## Release trust and acquisition

The trusted public key verifies a schema-1 envelope containing `key_id`, base64
`payload`, and base64 DER ECDSA-P256/SHA-256 `signature`. Verification covers the
exact decoded payload bytes before JSON interpretation. Each release names one
platform, an immutable catalog, application/dependency versions, SHA-256
checksums, byte sizes, recorded source commits, and compatibility policy. A
Linux tenant release may also name a qualified VM image. A release for another
platform is rejected before artifact staging or service changes.

During signing-key rotation a local installation's anchor file
(`updates/bootstrap/<baseline>/release-public-key.pem`) never changes. Bootstrap
CLIs from before rotation compare it byte for byte with their compiled key before
they dispatch a command, so they keep working after an update. A newer helper
records its added keys in `release-trust-extension.pem` beside the anchor. It
writes that file only when the bundle contains every anchor key, the installed
selection verifies with the current keys, and the running helper is the launcher
staged from that selection. Every reader refuses an extension file that omits an
anchor key. If an anchor holds a bundle (written by the first rotation release),
the next helper restores the single original key and moves the bundle to the
extension file. It refuses an anchor that carries a key it does not know. Until
bootstrap CLIs are refreshed, releases must stay signed with the original P-256
key, because pre-rotation bootstraps verify the selection with only that key.

The Mac adapter accepts immutable assets from
`https://github.com/gethamster/system/releases/download/RELEASE_TAG/ASSET_NAME`.
Each scope has its own signed `system-update-SCOPE-darwin-arm64.json` envelope.
The normal Mac update target is the newest published, non-prerelease release carrying its scoped Mac update manifest. It is independent of GitHub’s global Latest designation, so other platforms retain their existing release. An explicit
`--version RELEASE_TAG` selects an immutable release. The private repository
uses the existing authenticated `gh` client. Mac installations do not need a
GCP account, service-account key, tenant project, or dashboard status record.

Private Linux installations read artifacts from either `gs://<artifact-bucket>/`
or `s3://<artifact-bucket>/`, selected by the configured update manifest URI. The stable envelope is `channels/stable.json`; pinned releases resolve to `releases/<release-id>/manifest.json`. Current installations select application releases through the signed System release tracks; the legacy fixed-canary channel is retired. Every image includes its own signed `manifest.json` and catalog in the distribution directory so initial receipts and rollback retain verified provenance.

Google-hosted installations use their attached service account's metadata
credentials. AWS installations use `AWS_REGION` (or `AWS_DEFAULT_REGION`) and
short-lived credentials from the standard AWS environment, web identity, EKS
Pod Identity, or EC2 instance role. Private S3 downloads retain bounded streaming;
temporary signed URLs stay inside the process and are never included in errors.
S3 status writes use entity-tag conditions, and native EC2 status records obtain
the instance and AMI identity through IMDSv2. Installation roles need read access
to the selected artifact bucket and their own control records, plus read/write
access to their own status prefix. They need no stored access key. HTTP requests
have deadlines, reject redirects, encode object names, and enforce response-size limits. Archives stream to disk instead of being buffered in memory. Image baking, new-artifact staging, and portable native installations verify archive checksums, contents, executable architecture, and per-file receipts. Host startup and reuse of prepared artifacts validate the protected root-owned receipt, artifact identity, exact file inventory, executable header, and nonwritable ownership chain without decompressing or rehashing each payload. Existing writable or untrusted prepared directories are rejected before any permission repair. The native preparer caps each actual decompressed stream and declared payload at 4 GiB, counts at most 100,000 filesystem entries and 100,000 metadata headers, with a combined raw-header cap of 100,000 on Linux and 200,000 on macOS, bounds extension metadata to 64 KiB per entry and 16 MiB in aggregate, and allows at most 16 MiB of trailing zero padding for legacy producers. A bounded raw-header preflight runs before extraction or automatic tar metadata allocation. The 512 MiB disk reserve is checked before copying, before extraction, and before each payload write. Signed cached release metadata and archives permit rollback while release storage is unavailable.

The updater admits new cache bytes within a 3 GiB logical-size budget. A missing
archive or catalog also requires 512 MiB of free disk beyond its size. A verified
cache hit bypasses that admission check. The updater reads an existing baked
catalog directly after exact signed digest and length validation, without another
cache copy.

Mutating update and authorized retirement operations verify candidate manifests,
then collect unreferenced updater-owned content before acquisition under the
existing maintenance lease. Before cache collection, the updater removes its
interrupted `.download-*` regular files through the existing recovery step.
Unexpected file types still prevent recovery. Collection preserves current and
previous selections, pins, readers, journals, signed provenance, and every active
acquisition candidate.
Composed staged catalogs remain protected through their retained artifact roots.
Planning, status, and reader resolution do not collect.

Healthy no-change application and ordinary successful rollback also collect.
Cleanup refusal appears as `cleanup_held`; it does not change a healthy service
result into failure. Unknown ownership or missing authenticated recovery inputs
still prevent unsafe collection. Required retained content can exceed the ceiling,
so collection cannot guarantee admission. Collection preserves retained content
and does not raise the cache budget. This cache ceiling is not a bound on extracted
prepared binaries or all other files on the installation filesystem.

## Durable state and recovery

Control records live in the installation's `updates/` directory. Mac
installations keep them in their existing private state directory, normally
`~/.local/share/hamster-system/local` or `studio`. Linux tenants keep them on
the persistent data disk; the parent is owned by root and traversable by the
service group, so service identities cannot replace updater state. Receipts
are mode `0600`. Writes use a private temporary file, file synchronization,
atomic rename, and parent-directory synchronization.

Before changing services, the updater records the prior selection, proposed selection, affected services, and operation identity in `journal.json`. Selected versions are committed only after affected services and the complete catalog pass health checks. A failed application attempts rollback only when the signed release permits backward-compatible rollback. Rollback reconstructs the previous selection from verified signed manifests and checks artifact provenance again.

On Linux, affected selected and retired services stop in reverse persisted installed-catalog order, including during journal replay. That order is not always the journal's prior catalog order. Selected services start in forward destination-catalog order. Retired services outside the installed order must already be stopped before their remaining owned definitions can be removed.

A failed release is held from further timer retries, and a manual rollback holds the rolled-back release. A different selected catalog can proceed; an explicit `system update` retries after operator review. The committed release generation high-water mark survives rollback to prevent signed channel replay from lowering the automatic update floor.

An interrupted update leaves its journal durable and blocks competing
application and lifecycle mutations. On Linux it also blocks OS maintenance
and VM replacement. `system update --rollback` performs explicit recovery. If
rollback health checks fail, the journal remains and status reports
`recovery_required`. After a failed update that converted sandbox keys,
`system update --rollback` retries that release instead of going back.

An update that replaces Studio first copies the Studio database (`pg_dump`) into the update state, and refuses before anything stops when the copy and a 512 MiB reserve would not fit on disk. If that same update fails and rolls back, the copy is restored before the previous Studio starts, so a migration the newer Studio applied cannot keep the previous one down. The newer Studio ran only inside the update's readiness window, so the restore discards at most what it wrote there. The copy is removed when the update is committed; a later explicit rollback keeps the database and relies on the previous Studio accepting a newer, additive schema.

Signed schema ranges are admission requirements. A required schema that the host cannot observe stays held; the updater never substitutes an assumed version. Releases marked incompatible also stay held.

An Agent release whose authored `sourceRevision` differs from the installed one is an owner migration. The updater admits it only when the Agent itself is selected, both owners are known and unambiguous, and the signed release names the new owner in `authored_owner_revision`; a release that omits the field cannot change the owner. A native installation runs one Agent per state and replaces it in place: the update stops the previous owner, renders the new revision into Studio's and the Agent's organization routes on the same listener and Agent state, and starts it. The new owner admits none of the previous build's runs, so an operator compatibility list for them is dropped. Studio then moves conversations to the new owner (ADR 0008): conversations in a serving team workspace follow at once and keep their sessions, a delivery thread keeps the sandbox and grant it booted with, and any other conversation ends its session once idle and continues on the new owner from Studio's transcript. If the new owner does not become ready, the update journal restores the previous configuration and revision, which migrates back the same way. A Studio-only update keeps the installed owner, so it stays held when the release names another one.

Studio's poll and `system update` run the CLI that installed the system until an update selects a newer one. When that CLI refuses the selected track's release, it downloads and verifies the release's own `system-helper`, copies it to `updates/handoff/system`, and runs the same command with it once (`SYSTEM_UPDATE_HANDED_OFF` marks that run, so its refusal is final). A release that failed its health check is held, not handed off. A Studio that this run restarts polls through that fixed copy, which a rollback's cleanup leaves in place. A newer release's admission rules therefore reach an installation whose own CLI predates them. CLIs from before about 21:30 UTC on 3 December 2026 have no hand-off and refuse every Agent owner change; re-running the installer replaces them.

Publishing a stable channel does not authorize an unsupported migration. Release publishers must assert backward compatibility only after testing it; schema-changing work requires its explicit migration path.

## Dashboard reconciliation and replacement

The Linux tenant timer checks desired state every minute with jitter. Mac
updates run through the local CLI and do not use this dashboard polling path.
Desired tenant records are stored at:

```text
gs://<status-bucket>/control/runtime/<tenant>/desired.json
```

They carry a monotonic generation, channel, pause flag, artifact pins, optional image request, and an optional maintenance operation (`quiesce` or `resume`). A pause holds automatic application changes. Use the signed release-track controls for current installations.

Application updates, OS maintenance, and replacement share `state_dir/.maintenance.lock`. Replacement writes a durable `updates/quiesced.json` marker before stopping writers. The marker survives reboot and prevents normal service startup until a matching resume operation arrives. The independent updater timer continues running.

Resume durably records `updates/resume-pending.json` with the operation ID and desired-generation floor before it removes the quiescence marker. Authorized service startup can then proceed. A retry must use the same resume operation and a generation at least as high as the recorded floor. It restores the verified persisted selection even if the marker is already absent or updates are paused.

For an unpaused tenant, resume then reconciles the desired signed channel and pins before it acknowledges readiness. A paused tenant retains its prior application selection. Resume removes pending intent only after health checks and durable acknowledgement.

Handled current-selection apply/resume errors and desired-release reconciliation errors restore the quiescence marker and quiesce services. Later final-health, acknowledgement, or pending-cleanup errors retain pending intent without a new quiescence action. Services can remain active. Pending intent alone does not block explicit application-journal recovery. If both a quiescence fence and an unfinished application journal remain, automatic resume stays blocked.

The dashboard clears the maintenance request after it verifies the matching instance, operation, desired generation, and readiness.

The guest conditionally writes only its own report:

```text
gs://<status-bucket>/runtime-status/<tenant>/current.json
```

Reports include the persistent installation UUID, actual cloud instance ID and boot image, acknowledged desired generation, System version, catalog digest, per-artifact versions, per-service health, status, maintenance operation, and quiescence. They do not contain internal credentials or rendered catalogs. IAM must grant read access to release objects and the tenant's own desired object, plus status-object read/write access only under its own report prefix. No queue or Firestore dependency is introduced.

## Validation boundary

Rust tests cover signature tampering, wrong trust keys, platform and catalog binding, streaming checksum/size checks, HTTP metadata authentication, conditional status writes, targeted application/dependency selection, pins, pause, quiescence, failed readiness rollback, durable interruption recovery, unsupported schemas, owner gates, and receipt tampering. Local mocks exercise the update protocol without changing a real host.

Mac release qualification must additionally exercise a complete native
installation, signed-baseline adoption, real component and dependency changes,
unaffected process identities, pins, failed health checks, interruption recovery,
and persistence after restart. Synthetic catalogs do not qualify a distributable
Mac release. Keep the qualification installation separate from existing users'
state and credentials.

These tests do not qualify a VM tier. Complete-catalog startup, the 30-minute memory/swap observation, real OS patch/reboot, data-disk replacement, unique first-boot credentials, and the public Studio browser outcome require the separate GCP qualification run.

## Producing Mac update metadata

`scripts/native-local-darwin-build.py` produces an owning payload, source/build
receipt, and archive for one supported changed component: `studio`,
`system-helper`, `agent`, or `zitadel`. It uses the existing owner commands and
the same inventory/archive checks as the complete Mac catalog assembler.
Run it on an Apple Silicon Mac with the required owner toolchains installed.
The source checkout must be clean at the accepted commit; the component version
is an explicit input from the owning release, not another version policy.

```sh
python3 scripts/native-local-darwin-build.py \
  --component studio --source /clean/system --source-commit FULL_COMMIT \
  --version COMPONENT_VERSION --work /private/build/studio \
  --cache /private/cache/system-mac --output /private/artifacts/studio \
  --preparation-inputs /private/verified-artifact-inputs \
  --preparation-sources /private/verified-source-inputs
```

Studio requires the installation-pinned Linux ARM64 Releases worker receipt and
artifact under `preparation-worker`, plus the frozen `sre.bundle` and `sre.json`.
The owning builder packages these resources before recording its payload inventory.
See [candidate input wiring](../.dagger/README.md#dependency-preparation-candidate-inputs)
for the existing managed input paths and current individual-component R2 publisher.

The command builds in a separate checkout and holds an exclusive lease on the
specified Cargo cache through staging. Give it new work/output directories;
existing evidence is never overwritten. The cache may be reused by subsequent
invocations. Keep other builders off that cache unless they use the same lease.
Build logs remain private in the work directory. Receipts record source/tree,
source-archive and recipe hashes, tool versions, exact commands, and measured
output files. Runtime credential environment variables are not forwarded.

For Agent, also supply `--catalog EXISTING_NATIVE_CATALOG`: its local execution
configuration is passed unchanged to the owning package script and verified
against the resulting package. For Zitadel, supply `--upstream-source` pointing
to a Git repository containing the owner recipe's pinned upstream revision, and
use `--python` with Python 3.12 or newer. The existing identity recipe still owns
its upstream checksum and listener patch. Supply `--upstream-archive` to reuse an
already acquired source archive after checking that checksum, including for
private source acquisition. Its upstream source identity is
recorded separately from the System recipe source. Helper builds verify all
three helper binaries, the requested version, track validation/resolution, and
rejection of an unsupported track schema.

The returned `payload` and `receipt` paths, plus the owning source repository,
are inputs to `native-local-darwin.py assemble`. Preserve the build work/evidence
until the release is accepted; reuse unchanged component archives through that
assembler. These commands do not sign, publish, install, or qualify a runtime.
The existing authorized publisher emits the component event once every
required target is available.

Mac catalogs carry local sandbox access, because Studio places sandboxes only
through it. `scripts/native-local-darwin-sandbox.py --catalog CURRENT --output
CANDIDATE` adds the `openshell` (qualified OpenShell release),
`local-sandbox-access` and `sandbox-images` components, the `openshell-gateway`
and `sandbox-access` services, and the `system sandbox prepare` and
`system sandbox enroll` initialisers. Prepare checks the user's Docker, loads
the owner images, creates the gateway PKI and writes the gateway and access
configuration from the installation's own identities; enroll registers the
local tenant with a generated provisioner credential, so no Google identity is
needed. The candidate is the `--catalog` input to `native-local-darwin.py
assemble`.

Linux local catalogs carry the same overlay (`--platform linux-x86_64`). The
`linux` step of `native-local-darwin-release.py` adds it once, from the archives
named under `linux.sandbox` in `release.json`: `openshell` holds
`bin/openshell-gateway` and `bin/openshell-driver-docker` from the qualified
OpenShell release, `local-sandbox-access` holds `bin/system-sandbox-access`, and
`sandbox-images` comes from `scripts/native-local-sandbox-images.py` (the
`standard` thread and workspace images of a `delivery-threads` artifact, as
gzipped `docker save` tars). On Linux, `system sandbox prepare` runs the
supervisors on the host network, because Docker Engine's bridge cannot reach the
gateway's loopback listener; on a Mac they use Docker Desktop's bridge and
`host.docker.internal`. Prepare accepts a loaded image under its image ID or its
manifest digest, since Docker Engine's containerd image store names images by
manifest.

On both platforms the overlay also adds what Chief needs, to catalogs that
already have sandbox access too (composing is idempotent): the `sandbox-owner`
service (`system-agent minion-owner` from the agent artifact, which starts
Chief's workspace and threads through sandbox access), Studio's knowledge store
(a versioned `knowledge` bucket in the installation's RustFS, created at each
start with the MinIO client the Our Git bucket step uses) and a bounded
interactive model policy. The owner delivers the agent into each sandbox: a
Linux agent package carries that bundle (`sandbox/agent.json`, built from its
own executable), but a Mac package cannot, so the Mac catalog gains a
`sandbox-agent` component: a directory holding `agent.json` and `agent.tar.gz`
from `apps/agent/scripts/native_package.py` run for `linux/arm64`. The Mac
`assemble` step refuses to compose without that payload when the catalog lacks it.

That sandbox agent is the agent Studio calls for Chief, but it is published as its
own component, apart from Studio and the Mac `agent`. Its Releases recipe,
`.dagger/sandbox-agent-darwin.json`, builds it from the agent's own source paths
and SDK input on `linux/arm64`, so every agent change rebuilds it. `assemble` also
reads `contracts/interfaces.json` at the Studio and sandbox agent commits the
catalog would pair and refuses it when either speaks a level the other does not
serve. A Studio that signs a newer session proof than a stale sandbox agent
accepts would otherwise install and refuse every Chief message.

`scripts/portable-native-release.py` assembles the same schema-1 release payload
used by the shared engine. It retains the complete native catalog and its
recorded source identities. It does not build binaries, qualify a runtime,
publish assets, or promote a channel.

The default platform remains `darwin-arm64`. For a complete Linux AMD64 catalog,
pass `--platform linux-x86_64` on both unsigned and signed invocations, together
with `--native-baseline /private/signed-native-baseline.json`,
`--public-key /private/system-release-public-key.pem`, and
`--native-tools-dir /clean/release-tools/scripts`. The operator's native validator
authenticates the baseline and generated payload. Linux metadata retains the
baseline's qualified VM image and uses only the existing private GCS release
namespace, which the managed VM can read without GitHub credentials. Exact
unchanged artifact pins retain their baseline URLs; changed identities use the
new release prefix. The generation must advance the baseline. Every
archive's catalog platform must match that selection; mixed platforms and
incomplete service inventories are rejected. Linux output uses
`system-native-local-linux-x86_64.json`,
`system-update-local-linux-x86_64.payload.json`, and
`system-update-local-linux-x86_64.json`. The same archive verification, exact-byte
signature checks, source identities, and immutable-output rules apply.

```sh
python3 scripts/portable-native-release.py \
  --catalog /private/candidate/system-native-local-darwin-arm64.json \
  --scope local --release-id RELEASE_TAG --generation GENERATION \
  --system-version VERSION --artifacts /private/candidate \
  --backward-compatible --output /private/update-metadata
```

This writes a canonical catalog and
`system-update-local-darwin-arm64.payload.json`. Sign those exact payload bytes
with the release signing key outside this script. Repeat the same command with
`--signature /private/signature.der --public-key /private/release-public-key.pem`
to verify the P256/SHA256 signature and write
`system-update-local-darwin-arm64.json`. Existing output files must match
byte-for-byte; the producer never overwrites a different release.

`--artifacts` verifies actual archive hashes and lengths before metadata
assembly. Omitting it produces metadata without attesting locally acquired
archive bytes; published candidates still require archive and runtime
qualification. The installer checks archive contents and executable
architecture independently.

For Mac, use `--asset-release EXISTING_TAG` to reference unchanged archives from an
existing immutable release. `--artifact-overrides FILE` accepts an object keyed
by artifact ID, with optional `kind`, `version`, and `release` fields. Known
catalog IDs have an application/dependency classification; an unknown ID
requires an explicit kind. Without an explicit version, the artifact's version
is its full `sha256-DIGEST` identity. These values never replace its actual
`sourceCommit` or checksum.

Backward compatibility is false unless `--backward-compatible` is explicit.
Assert it only after testing the rollback path. `--schema-ranges FILE` supplies
the observed compatible schema ranges; missing ranges do not authorize a
migration. Repeat assembly for the Studio scope with its own catalog and
qualification evidence. Publish metadata and assets only after the full
candidate passes the appropriate release gates.

## Releasing a Mac track update

`scripts/native-local-darwin-release.py` runs the commands above in order for
one release of the local Mac target and the Linux system helper. It holds
nothing release-specific: one work directory per release holds a
`release.json` and everything the steps write. Nothing is uploaded by hand.
Each Mac asset sits on a GitHub prerelease, and the scheduled public mirror
copies everything the CLI reads to `dl.tryhamster.dev`
(see [release tracks](release-tracks.md)).

Use Python 3.11 or newer (the Command Line Tools Python 3.9 cannot negotiate
TLS with `dl.tryhamster.dev`), with the operator environment exported:
`SYSTEM_PROJECT_ID`, `SYSTEM_ARTIFACT_BUCKET`, `SYSTEM_STATE_BUCKET`,
`SYSTEM_INSTANCE_ID`, and `SYSTEM_KMS_KEY` (the release signing key version)
for `sign`.

```json
{
  "source_commit": "FULL_ACCEPTED_COMMIT",
  "release_tag": "v0.1.44-example.1",
  "system_version": "0.1.13",
  "payloads": "/private/release/payloads",
  "tools_dir": "/clean/release-tools/scripts",
  "components": {
    "system-helper": {"version": "0.1.13"},
    "local-sandbox-access": {"kind": "application"},
    "openshell": {"version": "0.1.11-system.1", "source_commit": "OPENSHELL_COMMIT",
                  "release_assets": {"cli": "/private/openshell-aarch64-apple-darwin.tar.gz",
                                     "gateway": "/private/openshell-gateway-aarch64-apple-darwin.tar.gz",
                                     "driver-docker": "/private/openshell-driver-docker-aarch64-apple-darwin.tar.gz"}}
  },
  "linux": {}
}
```

`components` names exactly the Mac payloads this release rebuilds. Each one is
the directory `payloads/NAME`, in the layout its catalog entry expects (for
example `bin/system` and `LICENSE`). A component's version defaults to
`source_commit`. `kind` is required for components that the metadata producer
does not classify, such as `local-sandbox-access` (application) and
`sandbox-images` (dependency). `release_assets` records the original upstream
archives of a qualified external release, as the OpenShell receipt requires.
`linux` enables the Linux helper. Its payload defaults to
`payloads/linux-system-helper` (`bin/system`, `lib/libgcc_s.so.1`, `LICENSE`).
Optional `mac.generation`, `linux.generation`, `mac.backward_compatible`, and
`baseline_track` (default `general-release`) override the defaults.

Build the payloads from the clean accepted commit with the owners' existing
commands before the first step. For the Mac helper and local sandbox access, run
`cargo build --release --locked` for `--bin system` and in
`packages/sandbox-access`. For the Linux helper, run the same build in the
`rust` x86_64 Debian image and copy its `libgcc_s.so.1`. For the sandbox
images, run `docker build --platform linux/arm64` of
`sandboxes/environments/Dockerfile` for each image target, then `docker save`
each image beside `images.json`. Save the published release list in the checkout,
where Git ignores it, then run each step with `--work /private/release/WORK`:

```sh
curl --fail --silent --show-error https://dl.tryhamster.dev/channels/tracks.json |
  python3 -c 'import base64, json, sys; sys.stdout.buffer.write(base64.b64decode(json.load(sys.stdin)["payload"]))' \
  > distribution/tracks.json
python3 scripts/native-local-darwin-release.py baseline --work "$WORK"
python3 scripts/native-local-darwin-release.py receipts --work "$WORK"
python3 scripts/native-local-darwin-release.py assemble --work "$WORK"
python3 scripts/native-local-darwin-release.py linux --work "$WORK"
python3 scripts/native-local-darwin-release.py sign --work "$WORK"
python3 scripts/native-local-darwin-release.py stage --work "$WORK"            # prints
python3 scripts/native-local-darwin-release.py stage --work "$WORK" --execute  # uploads
python3 scripts/native-local-darwin-release.py tracks --work "$WORK"
python3 scripts/native-local-darwin-release.py layout --work "$WORK" --check-origin
```

- `baseline` reads the selected track's Mac and Linux targets from
  `distribution/tracks.json`. It downloads the signed manifests and catalogs,
  then every Mac archive this release reuses, and verifies each one against its
  signed pin.
- `receipts` writes the owning receipt for each changed payload (file
  inventory, source commit and tree, or upstream release assets).
- `assemble` adds the [local sandbox overlay](#producing-mac-update-metadata)
  when the baseline catalog does not have it yet. It assembles the Mac catalog
  with `native-local-darwin.py assemble`, then writes unsigned metadata with
  `portable-native-release.py`. Unchanged artifacts keep their signed pins, and
  new archives join this release tag.
- `linux` archives the Linux helper reproducibly and writes the
  `RELEASE_TAG-linux` metadata against the signed Linux baseline.
- `sign` signs each exact payload with `gcloud kms asymmetric-sign` and reruns
  the producer with `--signature`, which verifies it and writes the envelope.
- `stage` creates the GitHub prerelease and uploads the Mac envelope, catalog,
  and new archives. It copies the Linux metadata and helper to the private
  `releases/RELEASE_TAG-linux/` prefix with `--no-clobber`. Without
  `--execute`, it only prints the commands.
- `tracks` points developer-preview, and only developer-preview, at the new
  Mac and Linux targets, with new component pins, the next generation, and
  `release_id` derived as `update-release-tracks.py` derives it. The release
  contracts in `tools_dir` validate the result.
- `layout` is the offline dry run of the public mirror for the staged tracks.
  It fails if the plan omits any object the CLI reads: the update manifest,
  catalog, and every archive at `releases/TAG/NAME`. `--check-origin` reports
  which of them are already public.

After developer-preview is published, promote one adjacent track per pull
request: `publish-tracks.py prepare --source developer-preview --destination
early-release`, then `--source early-release --destination general-release`.
Each change is the source entry with the next generation and the destination's
own feature flags.

## Frozen Mac release smoke

`scripts/native-local-darwin-smoke.py` consumes prebuilt, signed artifacts and
uses the existing native installation CLI for explicit local delivery
verification. It is not a credential-requiring promotion gate. Its mirror contains `tracks.json`
and `<release-id>/<asset>` entries. The selected catalog directory must also
contain the exact reused archives required by a directory installation.

```sh
python3 scripts/native-local-darwin-smoke.py \
  --manifest /private/smoke-mirror/tracks.json \
  --public-key distribution/native/release-public-key.pem \
  --mirror /private/smoke-mirror --track developer-preview \
  --entry-digest "$EXPECTED_ENTRY_DIGEST" \
  --chatgpt-access-file /private/ephemeral-client/access.json \
  --state-dir /private/native-smoke-state --port-offset 10000 \
  --output /private/smoke-result.json
```

The state and result paths must be new. The selected package retains its local
execution profile; the access-file option references an explicitly supplied
private ChatGPT client file without copying its credentials. Native identity
provisioning creates fresh installation-owned principals and keys through the
catalog's existing identity service. Missing provider input, unsupported
backends, and insufficient measured resources hold the smoke instead of reducing
the catalog or substituting a provider.

The script verifies the root, target, catalog and archives, installs every
service, checks the installed digest, component versions, flags and health,
and repeats reconciliation in a fresh process after stop/start. A disposable owner is registered through the
normal login-bound setup API, and authenticated feature values are checked before
and after restart; its generated password and session remain in memory. The script removes
the installation's own hashed LaunchAgent while using the frozen mirror. This
proves browser-independent reconciliation; automatic updates from the ordinary
live feed require their separate real installation check. Successful runs remove
their processes, timer, state and temporary helper. Failed cleanup retains the
owned state and recovery helper; private diagnostics are retained on failure and
must not be published with the result.

## Local bootstrap and launcher ownership

New signed local distributions, on macOS and on Linux, register their update baseline after native installation is healthy. A repeated installation registers a missing baseline from the signed release it installed, then applies the selected track's current release; a failed update leaves the installation running and is reported. On a Mac, a launchd agent polls for updates every minute. On Linux, the running Studio polls through the installation's CLI; a managed Linux host instead uses its root systemd timer. Existing installations adopt an exact signed baseline before their first update. The updater validates the installed artifacts and launch recipe; it preserves scope, port offsets, data, and private configuration. A missing or mismatched baseline holds adoption.

The downloaded CLI is a bootstrap. When the selected `system-helper` changes, it dispatches installation lifecycle and update commands to a signature-verified, installation-scoped CLI under `updates/launchers/<artifact-sha>/system`. Updating one installation does not overwrite another installation’s CLI or a package-manager executable. Rollback selects the preceding helper. Current, previous, pinned and interrupted-update artifacts remain retained; only recorded, unreferenced updater files are collected. `system --version` identifies the bootstrap; `system update --status` identifies the selected component versions.

Update rendering uses the installation’s saved configuration and explicit private inputs. It does not adopt credentials from the caller’s shell environment.

## Studio Settings

Installation administrators can use **Settings → Updates** to check the signed
channel, compare installed and available component versions, and download and
install the exact checked selection. Studio shows acquisition, service restart,
health verification, and recovery errors. Closing the browser or restarting
Studio does not cancel an accepted Linux update. The existing root
`system-native-update.service` consumes the request on its next poll; it retains
the maintenance lock, fleet pins, pause and quiescence rules, signature checks,
generation floor, dependency order, focused readiness checks, and rollback.
No VM restart is involved. An interrupted update with a journal still requires
operator recovery through `system update --rollback`.

Nightly updates are disabled initially. Save a UTC time to opt in; the existing
poller attempts the channel once per UTC date after that time, including after
a missed start; a wait for a Studio sign-in does not use up that date's attempt.
Failed selections remain held by the existing updater. Saving
a disabled schedule selects manual updates. Fleet maintenance requests continue
to take precedence. On Apple Silicon Macs, the native Studio launcher starts
polling the same installation-owned CLI while Studio is running. A detached
update child survives a Studio restart; the saved schedule resumes when Studio
returns. Release acquisition still requires the installation's existing GitHub
access; Settings never enrolls a credential or copies a caller's login.

### Linux activation requires an explicit operator decision

The Linux request handoff ships disabled. The root-owned host configuration
option `settings_updates_enabled` defaults to `false`; existing fleet polling
keeps its current behavior. Publication alone does not enable it. Review and
approve this access scope before enabling the option in both the private
`/etc/system/host.json` and its root-owned `host-service.json` projection, then
restart only Studio to receive the launcher connection:

- Studio's HTTP endpoint `/api/v1/system/updates` requires an existing
  `identity_administrators` binding belonging to the current authenticated OIDC
  or recovery session. Existing session and CSRF enforcement applies; organization
  administration alone does not grant this permission.
- The existing Unix account `system` can enqueue one bounded JSON request in
  `<state>/data/system-update`. All current native application services share
  this UID, so the filesystem boundary trusts that account, not a distinct Studio
  UID. Enabling this handoff admits that shared account to these fixed operations.
  It does not give Studio root, sudo, systemctl, or direct access to updater state.
- The existing root timer accepts only **check**, **install the previously checked
  release and catalog digest**, and **save nightly time/enabled**. Requests cannot
  supply a command, arguments, filesystem destination, source URI, trust key,
  credentials, migration, identity binding, or permission changes. Unknown fields,
  oversized records, and invalid times are rejected. The updater independently
  resolves and verifies immutable signed releases using its existing trust.
- Requests and public status use a filesystem directory capability confined to
  already service-writable data. Durable settings, selection, journal and trust
  stay in the existing root-owned updater area. A service cannot forge the saved
  checked selection used to admit an installation request.
- Enabling Settings management switches ordinary application reconciliation to
  manual updates until a nightly schedule is explicitly saved and enabled.
  Fleet pause, pins, maintenance and the existing root timer remain in force.

This change does not modify a live host configuration, grant an installation
administrator, enable a live timer/schedule, or operate on a VM. An existing host
must first receive a qualified helper and Studio release through its current
operator delivery path. The first update cannot bootstrap this feature through
an updater it does not yet have.


### Explicit native service retirement

A complete signed release may omit the dropped Discovery/Run services (`runs`,
`horde`, `horde-setup`, `bridge` and `discovery`). Automatic and operator
updates to such a release, on Mac and Linux, retire exactly those services: the
journal records them, their processes or systemd units stop using the old owned
definitions, their data directories stay in place, and a rollback restores
them. `system update --plan` lists them as `retired_services`. Releases after
v0.1.37 also drop their `runs`, `horde`, `bridge`, `discovery` and `codex`
archives. Upgrade an older reader with `system update --install-reader` before
applying a release with this service topology; see the
[existing native reader migration](release-tracks.md#existing-native-reader-migration).
Use the explicit retirement below with the same service set when required.

Automatic updates still hold a catalog that removes any other installed service.
An installation owner can review and apply a signed retirement with a current System
CLI that supports the migration (use the newly verified CLI directly when the
installed reader predates this command):

```sh
system update --plan --retire-service admission --scope local --state-dir /absolute/state
system update --apply --retire-service admission --expected-manifest-digest DIGEST --scope local --state-dir /absolute/state
```

Use the manifest digest returned by the plan; repeat `--retire-service` for the
exact removed service set. The operation uses the ordinary signed selected track,
not a component override. Managed Linux uses the same flags with `--host-config`.
Existing model choices, credentials, data, and port offsets remain in place.

The updater journals the verified old and new catalogs and stops retired services
using their old owned definitions. It activates a changed System helper even when
no service uses that artifact. An interrupted migration holds ordinary polling;
repeat the exact apply command to resume that operation, or use the existing
explicit `--rollback` recovery. A different digest or service set cannot resume it.
No automatic update or Studio request inherits this one-operation authorization.
