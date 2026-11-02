# System CLI

`system` is the command-line application for installation and component integration. Its main entrypoint, local commands, and help live here. The existing `system-setup` package in `packages/system` builds the executable and owns reusable orchestration; worker and admission binaries belong to Delivery.

## Local development

Before the first run, make sure your Google account is a member of the
`developers@tryhamster.com` group. The group grants the development access
`cargo dev` needs: pulling the pinned Zitadel image from the `oss-foundry`
`dashboard` repository, and Vertex AI in `oss-tenant-team-systems` for Chief and
thread minions. Then sign in as that account:

```sh
gcloud auth login
gcloud auth configure-docker us-central1-docker.pkg.dev
gcloud auth application-default login
```

The first two commands let Docker pull the Zitadel image. The third writes the
Application Default Credentials that the model gateway uses. Without group
membership, `cargo dev` stops with `the identity service did not start: docker
run failed (exit 125)`. A new membership can take a few minutes to apply. If you
set `GOOGLE_CLOUD_PROJECT` to another project, your account also needs Vertex AI
access there.

From this repository, run:

```sh
cargo dev
```

Adam is the revision System pins in `apps/agent/Cargo.toml`, built exactly as
locked; the sandbox images reuse Cargo's checkout of that revision, so no Adam
checkout is needed. To try local Adam changes, set `SUPABUILD_ADAM_DIR` to your
checkout: host and image builds are then patched to it, and the committed
lockfiles are left unchanged.

It builds what changed and runs the complete stack in one terminal: PostgreSQL
and RustFS containers, the stack's own Zitadel identity service, an OpenShell
gateway, the Studio API and web app (with live reload), Chief's host process,
the minion ingress and the sandbox lifecycle owner. Chief serves members from
its team workspace sandbox, and each started thread gets a delivery minion in
its own sandbox (ADR 0005/0006). When ready it opens Studio and prints the local
founder's sign-in. Ctrl-C stops the processes. Data, sandboxes and grants persist
across runs.

The first start provisions Zitadel with
[the installation identity helper](../studio/deploy/identity/README.md): a
dedicated database in the stack's PostgreSQL and one container on
`127.0.0.1:28783`, with its state under `identity/` in the state directory.
The fixture's founder and teammate get verified password accounts there, linked
to their Studio users; `cargo dev login [--teammate]` prints the email and
password. Setting the identity variables (`SYSTEM_*_IDENTITY_FILE` and the
`STUDIO_ZITADEL_*`/`STUDIO_OIDC_*` settings from another helper's `backend.env`)
in your shell or `.env` uses that identity service instead.

Requires Docker (OrbStack or Docker Desktop) and Node. It downloads
OpenShell 0.1.6-system.1 on first run, verifying the published archive digests.
The tools live in a versioned state directory. `SUPABUILD_OPENSHELL_BIN` can select
an explicit directory containing both tools at that qualified version; an older
binary on `PATH` is not selected.

Credentials come from a gitignored `.env` in the System checkout, the usual
Rust convention (read with `dotenvy`); copy `.env.example` to start. Variables
already set in your shell take precedence. On every start `cargo dev` copies
them into the local gateway, so editing `.env` and restarting rotates them;
sandboxes only ever see placeholders.

To create `.env` with prompts instead of copying the example, use
[oss-platform](https://github.com/gethamster/oss-platform). Run its
`configure.py` from inside this checkout. Hamster developers add
`--map hamster.json` from that repository to get the Hamster defaults:

```sh
python3 /path/to/oss-platform/configure.py --map /path/to/oss-platform/hamster.json
```

- `GOOGLE_CLOUD_PROJECT`: Google Agent Platform project for Chief and thread minions
  (default `oss-tenant-team-systems`, global location, `gemini-4-argon`). It uses
  the Application Default Credentials from the setup above. OpenShell's `google-vertex-ai`
  provider stores the ADC refresh grant in the local gateway and refreshes
  short-lived tokens automatically. Sandboxes receive only token placeholders.
- `CLAUDE_CODE_OAUTH_TOKEN`: your own Claude subscription (`claude setup-token`)
  for coding sessions in threads you start.

Any member, including teammates, can instead connect their own Claude Code or
Codex sign-in in Studio under Settings, Coding subscriptions. `cargo dev help`
lists the other commands (`login`, `status`, `reset`).

Private state lives in `~/.local/share/supabuild/dev` (override with
`SUPABUILD_DEV_HOME`), never in the checkout. Ports are loopback-only in the
28xxx range, away from the 18xxx qualification candidates. `cargo dev` is a
development stack: it does not qualify a release or replace the runbooks.

## Installation commands

From the repository root, run `cargo run --locked --bin system -- --help`. Installed commands retain their existing behavior. `system resources export DIRECTORY` exports the embedded Compose, Helm, and example resources without needing a checkout. Private installation state must remain outside the entire source checkout.

Install the complete published product with `system install`. Use `system status`, `system stop`, and `system start` for its recorded lifecycle. See [the installation guide](../../docs/install.md) for credentials, supported platforms, and offline installation.
