# Native process profiles

This schema describes verified component archives and foreground processes. It is a preparation/launch contract, **not a complete native System distribution**. See the [current deployment profiles](../../docs/deployment-profiles.md) and [installation guide](../../docs/install.md).

The complete portable installer still requires the older Discovery/Run and bridge
composition. Native packaging does not remove those services or convert runtime
ownership. Current operator-selected host and tenant catalogs must be verified
independently; use the retained importer only with the exact selected catalog.

Supply normalized `.tar.gz` archives alongside a manifest matching `profile.schema.json`. Record their actual SHA-256, byte count, qualified source commit and host platform. Linux and macOS packages are separate inputs. Download private release assets beforehand through the authenticated GitHub CLI; the preparation tool does not store access tokens or fetch unverified URLs.

[source-inputs.v1.json](source-inputs.v1.json) records owning source revisions, locked build commands and checksum-pinned upstream downloads. These are build inputs, not installed artifact receipts. A producer must measure the normalized output archive and bind its actual bytes, digest and platform in the release catalog. Downloaded Linux archives remain Linux inputs; successful macOS qualification does not qualify them. PostgreSQL packages include their recursively resolved runtime libraries and shared files, and must pass initialization and SQL checks after relocation. WALGIT includes its compiled web assets and requires its documented Git, Git LFS and GNU coreutils runtime tools.

```sh
system native prepare /absolute/profile.json --state-dir /absolute/private/native-system
system native run /absolute/profile.json agent --state-dir /absolute/private/native-system
```

These commands live in the existing Rust System CLI and use the host `gzip` tool to read archives. Each `run` replaces the calling process with one service. The terminal, existing process manager, or sandbox execution API owns that process. There is no daemon/supervisor, background process adoption, Docker fallback, or install-time compilation.

Each service declares an artifact, executable path within the extracted archive, arguments, state directories, listening ports, fixed configuration and inherited environment names. `{artifact}`, `{state}`, and `{port:name}` substitutions produce absolute archive/state paths and explicit port values. Bind addresses belong in component configuration and should use `127.0.0.1`; a native process has no separate network namespace or automatic port allocation. Choose nonoverlapping ports before startup.

Secrets belong in declared inherited environment variables or private files referenced by component configuration. Manifest environment values are configuration, not secrets. Ambient provider credentials and Docker environment are omitted. Each service receives a private home directory; inheriting the owner’s `HOME` requires explicit opt-in through `inheritEnvironment`. Agent services default to the process backend. A signed service may select OpenShell with `SYSTEM_AGENT_SANDBOX_BACKEND=openshell`; `ADAM_SANDBOX`, if declared, must agree. Launch sets both values from that selection, never from an inherited backend. Docker and best-effort sandbox network bypasses remain rejected. The existing native-agent launcher must still verify its own package, deployment identity, owning organization revisions and model credentials.

For an existing native-agent archive, declare `bin/native_package.py` beneath its actual package prefix as `executable`, `python3` as `interpreter`, and pass `launch --package {artifact}/<actual-package-prefix> -- --host 127.0.0.1 --port {port:http}`. Declare the launcher-required owning environment names explicitly. For a retained catalog that includes the old Run service, declare its actual native `horde` binary and pass `--data-dir {state}/delivery daemon`. Configure accounts/projects through Horde's existing owning CLI/API; this runner does not invent them.

The source archive remains cached by digest. Every launch rechecks archive integrity and extracted file hashes against its actual bytes, so editing a receipt cannot authorize a changed executable. Repeated preparation preserves state and verifies the same extracted bytes. Checkout-contained or symlinked state is rejected. Component packages must use directories/regular files; links and devices are rejected during extraction. ELF/Mach-O headers must match the declared host; universal binaries require a qualified architecture-specific package. The Rust CLI also checks runtime Git ancestry, including worktree markers, so installed binaries cannot put private state inside another checkout.
