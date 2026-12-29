# Native process profiles

This schema describes verified component archives and foreground processes. It is a preparation/launch contract, **not a complete native System distribution**. See the [current deployment profiles](../../docs/deployment-profiles.md) and [installation guide](../../docs/install.md).

Complete native catalogs no longer include the older Discovery/Run composition:
the native assemblers remove Runs, Horde (with its setup listener and bridge),
the Adam Discovery host and the Codex CLI, and the updater retires those
services from existing installations. Native packaging does not convert runtime
ownership. Current operator-selected host and tenant catalogs must be verified
independently; use the retained importer only with the exact selected catalog.

Supply normalized `.tar.gz` archives alongside a manifest matching `profile.schema.json`. Record their actual SHA-256, byte count, qualified source commit and host platform. Linux and macOS packages are separate inputs. Download private release assets beforehand through the authenticated GitHub CLI; the preparation tool does not store access tokens or fetch unverified URLs.

Build each component from its owning repository at the revision selected by the target catalog. A producer must measure the normalized output archive and bind its actual bytes, digest and platform in that catalog. Downloaded Linux archives remain Linux inputs; successful macOS qualification does not qualify them. PostgreSQL packages include their recursively resolved runtime libraries and shared files, and must pass initialization and SQL checks after relocation. Use the [current deployment profiles](../../docs/deployment-profiles.md) to identify the required services; retained installer catalogs are not dependency lists for current System builds.

```sh
system native prepare /absolute/profile.json --state-dir /absolute/private/native-system
system native run /absolute/profile.json agent --state-dir /absolute/private/native-system
```

These commands live in the existing Rust System CLI and use the host `gzip` tool to read archives. Each `run` replaces the calling process with one service. The terminal, existing process manager, or sandbox execution API owns that process. There is no daemon/supervisor, background process adoption, Docker fallback, or install-time compilation.

Each service declares an artifact, executable path within the extracted archive, arguments, state directories, listening ports, fixed configuration and inherited environment names. `{artifact}`, `{state}`, and `{port:name}` substitutions produce absolute archive/state paths and explicit port values. Bind addresses belong in component configuration and should use `127.0.0.1`; a native process has no separate network namespace or automatic port allocation. Choose nonoverlapping ports before startup.

Secrets belong in declared inherited environment variables or private files referenced by component configuration. Manifest environment values are configuration, not secrets. Ambient provider credentials and Docker environment are omitted. Each service receives a private home directory; inheriting the owner’s `HOME` requires explicit opt-in through `inheritEnvironment`. Agent services default to the process backend. A signed service may select OpenShell with `SYSTEM_AGENT_SANDBOX_BACKEND=openshell`; `ADAM_SANDBOX`, if declared, must agree. Launch sets both values from that selection, never from an inherited backend. Docker and best-effort sandbox network bypasses remain rejected. The existing native-agent launcher must still verify its own package, deployment identity, owning organization revisions and model credentials.

For an existing native-agent archive, declare `bin/native_package.py` beneath its actual package prefix as `executable`, `python3` as `interpreter`, and pass `launch --package {artifact}/<actual-package-prefix> -- --host 127.0.0.1 --port {port:http}`. Declare the launcher-required owning environment names explicitly.

The source archive remains cached by digest. Every launch rechecks archive integrity and extracted file hashes against its actual bytes, so editing a receipt cannot authorize a changed executable. Repeated preparation preserves state and verifies the same extracted bytes. Checkout-contained or symlinked state is rejected. Component packages must use directories/regular files; links and devices are rejected during extraction. ELF/Mach-O headers must match the declared host; universal binaries require a qualified architecture-specific package. The Rust CLI also checks runtime Git ancestry, including worktree markers, so installed binaries cannot put private state inside another checkout.

For Foundry builds, import retained component outputs with
`scripts/managed-component.py` before running the existing assembler. Supply
`--plan`, `--component`, the controller's `--receipt` JSON containing `build` and
`result`, its trusted `--receipt-sha256`, `--artifacts` directory,
`--artifact-name`, and a new `--output` component directory. The receipt digest
belongs in the frozen assembly inputs; do not calculate a replacement digest
from an untrusted receipt. The importer verifies the accepted source commit,
platform, required check evidence, and artifact bytes, then writes the normal
component provenance consumed by `native-host-amd64.py assemble`. It performs
no build. Packaging retries use the same receipt and retained artifacts.

Local OpenShell components also carry `runtime-images/images.json` and the two
retained sandbox/supervisor OCI archives. The controller stages their exact
successful build outputs using `openshell-runtime-images.json`; the importer’s
`--runtime-images` input verifies those archives before recording complete payload
provenance. The signed component includes the image bytes, so installation needs
no private registry login. The launcher first compares the component with its
checksum in the signed catalog. Local preparation then checks the platform and the
image names, loads the archives into Docker, and configures the gateway with their
measured local image identities.

The names stand only in `openshell-runtime-images.json`: a component with new images
needs no change in the launcher. `index_reference` ends in `openshell-sandbox` or
`openshell-supervisor`, `@sha256:` and the full digest. A registry and path in front
are optional, because no image is fetched by this name. Each platform has its own
entry, so the two can have different digests. The launcher and the packaging apply
the same rule; `openshell-image-name-cases.json` holds the examples both are tested
with.

The local owner initializer resumes the explicit P384 sandbox-key migration
before the owner starts. It preserves sandbox IDs and workspace storage, retains
stopped sandboxes as stopped, and records completed rotations before restarting
previously running work. Retired gateway signing material remains offline; new
local gateway signers use P384 and new identity installations use RSA4096.
