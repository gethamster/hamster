# Dependency preparation

System owns this implementation. Customer repositories supply dependency inputs;
they do not supply a Dagger module. Studio discovers workspaces from an authorized
source checkout. Releases runs the installation-pinned module in the same Linux
image and `/sandbox/repos/<repository_name>` location used by a fresh thread.
Builders use the coding process home `/sandbox/.coding/home`; cache paths are
explicitly rooted in `/sandbox`, including `XDG_CACHE_HOME=/sandbox/.cache`.

`preparation.py` uses Python 3.11 or later and the standard library. Discovery does
not execute repository code or invoke target toolchains on the service host.

## Internal interface

- `discover --repository PATH --runtime FILE` returns `schema_version`,
  `preparations`, and actionable `unsupported` entries. Each preparation contains
  `workspace`, `ecosystem`, `manager`, dependency input hashes, `toolchain`,
  `runtime`, immutable `git_dependencies`, and its canonical SHA-256 `fingerprint`.
- Runtime identity contains `platform` (`linux/arm64` or `linux/amd64`), immutable
  `base_image`, installed module `implementation` SHA-256, `repository_name`, and
  optional installation-supplied `toolchains`. Omitted versions use the standard
  image's pinned defaults. Repository pins must specify full versions.
- The Dagger `verify` and `build` functions accept `platform`, verified customer
  `source`, frozen `preparation` JSON, optional authorized `source_inputs`, and an
  optional immutable `base_image` file. Verification only inspects source; the
  build function performs dependency installation once. The request carries `selection` (the
  discovery descriptor), `runtime`, `workspace`, `ecosystem`, `fingerprint`,
  `base_image`, and `implementation_sha256`. Imported image bytes are verified by
  the trusted worker against `runtime.base_archive_sha256` before invocation.
- `prepare` rediscovers the frozen selection in the target environment and emits
  only `manifest.json` and `dependencies.tar.gz`. Private Git mappings supplied by
  the controller identify `{input,remote,commit}`. Each input requires a verified
  `<input>.bundle` and `<input>.json` revision receipt; customer files cannot
  expand source authority. The builder never receives source credentials.
- `restore-boot --boot PATH --sandbox /sandbox` consumes the owner's authenticated
  receipts, actual image pin, and remaining startup transfer allowance. `index.json` contains
  the repository, build ID, preparation request, and both artifact digests/sizes;
  files live beneath `<boot>/<build_id>/`. The owner uploads `remaining-seconds`
  (30, minus the time already spent transferring and the time reserved for this
  commit: at most 5 seconds, and at most half of what the transfer left) and commits
  `index.json` last.
  The extraction deadline begins after clone/checkpoint restoration, excluding
  unrelated checkout time from the bounded transfer/extraction budget. It verifies the actual checkout and
  Linux architecture, stages safe regular archive entries, and installs complete
  cache entries before coding begins. It never waits for a build.
- `status` reads only `/sandbox/.system-minion/dependency-preparation.json` with a
  1 MiB bound. Missing evidence reports ordinary installation. Status is
  provenance, not authorization to publish a cache.

Artifacts are capped at 2 GiB compressed, 8 GiB expanded, and 200,000 files.
Restoration has one 30-second deadline including validation and extraction.
Existing cache entries are preserved; virtual environments and `node_modules`
are never restored. Interrupted installation rolls back only newly installed
entries and preserves all preexisting entries. Compiler clients communicate with
`sccache` through `/sandbox/.sccache.sock`, requiring no loopback network rule.
Git credentials, hooks, configuration, and files outside
allowlisted cache roots are excluded. Unsafe links, special archive entries,
wrong roots, corruption, incompatible inputs, and interrupted preparation fall
back to ordinary installation.

## Supported inputs and limits

Python supports `uv.lock` plus `pyproject.toml`, or `requirements.txt` with exact
pins and repository-local requirement/constraint includes. The pip path builds
wheels, then verifies that the complete dependency set resolves offline. Python
build-system requirements are cached while building; projects without reproducible
application requirements use ordinary installation.

Node supports npm, pnpm, Yarn, and text Bun locks. Cache preparation skips project
installation scripts; each thread runs its own installation and tests. Binary Bun
locks require conversion to `bun.lock`. Alternate npm/Bun versions currently use
ordinary installation; Node, pnpm, and Yarn numeric pins can select their tools.

Cargo prepares locked development/test builds with bounded local `sccache`, using
the standard image's Cargo profile defaults. Go prepares module downloads and
compiled packages, including workspace/local replacement sources in identity.
Project and package-manager configuration can still require OS libraries absent
from the image; those failures retain ordinary installation with the real error.

Git source mirroring supports credential-free HTTPS remotes pinned to full commit
IDs. SSH remotes and branch/tag-only pins currently use ordinary installation.
Go modules continue through Go's native module/proxy resolution; this module does
not infer authorization to an arbitrary private Git repository from a module path.

## Focused verification

Run `python3 -m unittest discover -s packages/dependency-preparation/tests -v`
with Python 3.11 or later. Tests exercise compatibility, source-only reuse, local
source invalidation, malformed inputs, corrupt receipts, archive traversal,
symlinks, timeout recovery, and fresh-thread restoration. End-to-end qualification
belongs to the installation's existing release smoke/eval workflow; passing these
unit tests alone does not qualify a release.
