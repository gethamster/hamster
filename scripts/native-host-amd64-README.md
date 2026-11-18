# Native AMD64 producer

These scripts run on the **Linux AMD64 Studio builder**, never during tenant
installation. They reproduce the selected catalog without the dropped
Discovery/Run composition: Runs, Horde (with its setup listener and bridge),
the Adam Discovery host and the Codex CLI are removed from the reference
catalog before planning and assembly. The scripts otherwise preserve the
existing native service catalog and replace its architecture-specific software
with measured AMD64 payloads. Producing artifacts
does not qualify the 1 GiB or 2 GiB tenant profile; that requires the separate
guest startup, persistence, update, browser, and 30-minute resource checks.

Use a clean, committed System candidate. Preserve all build outputs and caches on
failure. Use one cache per source repository/revision, as the builder script does,
rather than recompiling in a new cache for every component.

## Builder prerequisites

- Ubuntu24.04 AMD64, Python3, Git, GNU make, GCC/G++, binutils/readelf, OpenSSL3,
  pkg-config, clang, CMake, Perl, curl, unzip, and util-linux.
- Rust1.98.1; Go1.26.1; Node24.13.1; the owning projects' pnpm/Yarn versions.
- WALGIT requires **both** protobuf-compiler and libprotobuf-dev (including
  google/protobuf/timestamp.proto), libssl-dev, Git LFS, Git, and GNU coreutils.
- PostgreSQL needs bison, flex, libreadline-dev, zlib1g-dev, libicu-dev, and
  libssl-dev. Lsof needs libtirpc-dev.
- Provide local Git repositories/bundles named system, signals, releases,
  walgit, hyperdx, and lsof under the source directory.

Private Cargo dependencies must be fetched with the builder's authorized access
before the Agent packager cleans its runtime environment. An offline Cargo cache
and a local Adam Git mirror avoid retaining access tokens in packages. Do not
weaken the packager's environment filtering.

The recorded Studio build toolchain uses Node 24.13.1. The runtime acquisition
manifest pins Node 24.22.1 independently of that build toolchain, and each build
receipt retains the tool version actually used.

## Plan and build

Derive unchanged source revisions from the **published native catalog**.
Explicitly override components changed by this delivery. All revisions must be
complete Git commit hashes.

The published v0.1.11 reference catalog selects Node source
a08700240de25be6b1a20f74980c63ae14e64fb3. The current acquisition manifest selects
Node 24.22.1 at ce7aaf1cee78b8cf0ce17364260535c418d3ed26, so plans derived from that
older reference require the explicit Node override shown below. The importer
rejects a source mismatch before acquisition. Reproducing an older runtime
requires its recorded acquisition manifest as well as its recorded source plan.

```sh
python3 scripts/native-host-amd64.py plan \
  --catalog /inputs/reference-native-local-linux-arm64.json \
  --system-source-commit "$SYSTEM_REVISION" \
  --component-source "releases=$RELEASES_REVISION" \
  --component-source "node=ce7aaf1cee78b8cf0ce17364260535c418d3ed26" \
  --output /inputs/amd64-plan.json

python3 scripts/native-host-amd64-build.py \
  --plan /inputs/amd64-plan.json --sources /inputs/repos \
  --component system-helper --component studio --component agent \
  --work /work/source-stages --cache /cache/native --output /out/components

python3 scripts/native-host-amd64-import.py \
  --assets scripts/native-host-amd64-assets.json --plan /inputs/amd64-plan.json \
  --asset node --asset rust --asset go --asset mongodb --asset clickhouse \
  --asset rustfs --asset minio-client --asset postgresql \
  --cache /cache/downloads --work /work/dependencies --output /out/components
```

For a helper-only rebuild, use the new helper commit as the global System source
and explicitly override agent and studio to the exact source commits of their
retained payloads. Changing the global source otherwise selects that new commit
for all three System-owned components. The root manifest records the new
helper source tree, while each retained artifact keeps its own measured owner.

Other source stages are signals, releases, walgit, clickstack, and native-tools
(lsof). WALGIT also requires --tool-inputs
pointing to a JSON array of acquisition receipts for the builder's verified Git,
Git LFS, and coreutils packages. Each receipt names an actual absolute input path,
SHA256, and byte count. Include a package source/version in those receipts.

Run stages independently. Reuse already verified completed payloads and cached
downloads when retrying a failed stage. A failed stage directory is retained for
inspection; move it aside before a clean retry. --package-only requires the
original build-output.json and verifies every retained compiled output against
it. An old recipe without that receipt must rerun the current build against its
trusted Cargo cache; do not invent a replacement receipt for old outputs.

PostgreSQL installation aliases are normalized to internally owned plain files,
with a real compiled-prefix identity receipt created before dependency bundling.
The importer supports --asset postgresql --package-only only when its work is
retained. It validates that receipt before reuse. For older work without a
receipt, it verifies original source files against the pinned source archive and
runs incremental make install at the same recorded prefix before creating a new
receipt. If the compiled work was not preserved, use the cached verified source
archive and a fresh build; an installed prefix alone is not prior build evidence.

The source producer records clean source commit/tree and source archive hashes,
raw compiled-output identities, complete final file inventories, and auxiliary
inputs. ClickStack's System-owned adapter is independently measured against its
actual Git owner. Only dangling node_modules/.bin build-tool links left by
production focus may be omitted, with an explicit normalization receipt. Go
removes foreign .syso objects from its native compiler payload (including race
and BoringCrypto); Linux AMD64 ELF objects remain and removals are recorded.
Foreign ELF/Mach-O/PE executable headers otherwise
fail qualification.

Non-glibc runtime libraries are resolved with readelf and packaged without
rewriting executable bytes. Artifact-owned vendor libraries and constrained
$ORIGIN runtime paths take precedence over the builder's OS library cache;
conflicting bytes under one library name fail assembly. Existing vendor paths
remain intact. Glibc and the ELF loader stay Ubuntu-owned for OS
security patches. Tool wrappers bind their own library directories. ClickStack
executes the independently selected Node artifact; both Node and ClickStack
library directories are explicit. Targeted updates can therefore rebind the
runtime and restart the actual consumers.

## Assemble and publish

```sh
python3 scripts/native-host-amd64.py assemble \
  --catalog /inputs/reference-native-local-linux-arm64.json \
  --plan /inputs/amd64-plan.json --components /out/components \
  --version "$NATIVE_RELEASE_VERSION" --output /out/native-release
```

Assembly requires every artifact the reference catalog keeps and validates every
service's actual executable. It publishes the directory atomically after all
checks pass. The output contains:

- system-native-local-linux-x86_64.json and content-addressed component archives.
- distribution-manifest.json with native catalog, CLI, application, source tree,
  and measured asset identities. No Docker images or fabricated image receipts.
- provenance.json with complete component evidence and pending runtime
  qualification status, plus bin/system.

Keep this native release separate from the existing Mac/ARM latest release.
The legacy Docker distribution preparer still targets Mac/ARM; Linux native
hosts use the native catalog and the Rust host installer. The seed archive is
the complete release directory. The signed release-envelope JSON is a separate
artifact, signed by the publisher and used by tenant update verification.

Managed System helper imports also emit `<component>.cli-evidence.json`. Pass
that file to `package-distribution.py --cli-archive TARGET=PATH` and select
`--reuse-cli TARGET` to assemble the distribution from the retained helper.
The existing distribution producer rechecks the source, archive, member hashes,
license, and target headers. This path never invokes the helper compiler.

### Single-component releases

To release one System-owned component (`agent`, `studio` or `system-helper`)
against the signed local-linux-x86_64 baseline, build only that component with
`native-host-amd64-build.py`, then splice it into the baseline catalog:

```sh
python3 scripts/native-host-amd64.py splice \
  --catalog /inputs/signed-baseline/system-native-local-linux-x86_64.json \
  --component agent --root /out/components/agent \
  --receipt /out/components/agent.provenance.json --output /out/agent-release
```

The new payload is archived exactly as `assemble` archives it. Only that
artifact, its application row and the embedded asset list change, so
`portable-native-release.py --platform linux-x86_64 --native-baseline` keeps
every other pin byte-for-byte. The receipt's file inventory must still match
the payload, and every service that runs the component must find its
executable.

### Managed Agent source inputs

`scripts/managed-agent.py` consumes the controller-verified `source.bundle` and
`sdk.bundle`. It checks System's original commit and tree, then matches the SDK
commit to `apps/agent/Cargo.lock` before packaging. The private source service
owns repository access; the packaging worker needs no source credentials.

The `adam` commit is written only in the Cargo files. `.dagger/agent.json`
declares the `sdk` input as that repository with `apps/agent/Cargo.lock` as the
file that holds its commit, and Releases resolves the commit there for each
build (the Releases README, "Source inputs a recipe declares").
To move the harness, change the `rev` in `apps/agent/Cargo.toml` and
`apps/agent/extensions/system-shared/Cargo.toml`, update the lock, and merge: no
Releases project setting names the commit. The commit must be on `main` of the
enrolled `adam` repository. If it is not, Releases queues no agent build and
`GET /v1/managed/{tenant}/{project}/hold` says which input and commit it waits for.

The helper runs the existing native package builder and retains its completed
archive under the worker cache. Source, SDK commit, actual compiler, platform,
and execution settings identify that result. Later checks and exports verify
its recorded hashes and copy the completed files without compiling again.
