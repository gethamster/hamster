# Contributing to Hamster OSS

Thanks for your interest in Hamster OSS. Bug reports, fixes, documentation and
ideas are all welcome. This guide covers how to set up a development checkout,
which checks to run, and how to send a change.

Before you start on something large, open a [discussion or issue](README.md#community-and-support)
so we can agree on the approach first. For a small fix, send the change directly.

## Development setup

You need:

- [Rust](https://rustup.rs) (stable) with `rustfmt` and `clippy`
- [Node.js](https://nodejs.org) 24 and npm
- Python 3.11 or later
- Docker (Docker Desktop, OrbStack or Docker Engine), for database tests and the
  local stack
- Git

Each part of the repository is its own Cargo or npm project, so you only build
what you change. Rust builds are large; the repository's `.cargo/config.toml`
already keeps them small, and [sccache](https://github.com/mozilla/sccache) helps
further if you keep several checkouts.

### What works without any cloud account

| Component | Build and test | Notes |
| --- | --- | --- |
| Studio web app (`apps/studio/web`) | `npm ci`, `npm test`, `npm run build` | Runs offline after `npm ci`. |
| Studio server (`apps/studio/server`) | `apps/studio/scripts/check.sh` | Formatting, Clippy and unit tests. Database tests need PostgreSQL; see below. |
| `system` CLI (`apps/cli`, `packages/system`) | `cargo test --locked` and `cargo build --locked --bin system` from the repository root | |
| Chief and the delivery agent (`apps/agent`) | `apps/agent/scripts/check.sh` | Depends on [Adam](https://github.com/gethamster/adam), fetched by Cargo. |
| Everything at once | `./scripts/check.sh` | Slow; run only the parts you changed. |

Studio's database tests run against a throwaway PostgreSQL and an S3-compatible
store (for example RustFS or MinIO) in Docker. `apps/studio/scripts/check.sh --database`
names each setting it needs (`TEST_DATABASE_URL` and the others) when one is missing.

### The complete local stack

`cargo dev` builds and runs the whole product on your machine in one terminal:
PostgreSQL, the identity service, OpenShell, Studio, Chief and delivery
sandboxes. It is described in [the CLI guide](apps/cli/README.md#local-development).

> [!IMPORTANT]
> Today `cargo dev` still needs three things an outside contributor does not have:
> a Google Cloud project for model calls (`GOOGLE_CLOUD_PROJECT`), a service account
> that enrolls the local workspace, and a registry that serves our build of the
> Zitadel identity service. `.env.example` lists them.
>
> <!-- TODO(Max): publish a cloud-free local stack (a model API key or subscription instead of Vertex AI, and a public identity image), then replace this note. -->
> Until that lands, use the component checks above, or install a released
> Hamster OSS with the [quickstart](README.md#quickstart) to try a change in the
> product.

## Making a change

1. Fork the repository and create a branch from `main`.
2. Make the change. Keep it focused: one problem per pull request.
3. Run the checks for the components you touched (table above). If the change
   touches the Studio web app, also run `npm run build` there.
4. Studio database changes: a pull request adds at most one migration. Create it
   with `python3 -I apps/studio/scripts/migrations.py new <snake_case_name>`, never
   edit a migration that is already merged, and commit the regenerated
   `schema.sql`. [apps/studio/AGENTS.md](apps/studio/AGENTS.md#database-adr-0008)
   has the rules.
5. Open a pull request and fill in the template: what changes, why, and how you
   checked it. For a visible change, add a screenshot.

### Commit messages

We use [Conventional Commits](https://www.conventionalcommits.org): `fix: …`,
`feat: …`, `docs: …`, `refactor: …`, `test: …`, `chore: …`. The first line says
what changed for the people who use it, not which files changed.

### Writing style

User-facing text and documentation use plain, short sentences. Product names are
Hamster OSS, Chief, thread and delivery sandbox.
[docs/product-vocabulary.md](docs/product-vocabulary.md) explains how the team's
terms are kept.

### Working with a coding agent

You are welcome to use Claude Code, Codex, Cursor or another coding agent.
`AGENTS.md` and the skills under `.agents/skills/` are the instructions our own
agents follow; some of them describe the maintainers' workflow and do not apply
to outside contributors. You are responsible for every line you submit, and you
must be able to explain it.

## Contribution sign-off

<!-- TODO(Max): decide between the Developer Certificate of Origin (DCO) and a Contributor Licence Agreement (CLA), then replace this section. -->
**DCO or CLA: to be decided.** We will ask contributors either to sign off each
commit under the [Developer Certificate of Origin](https://developercertificate.org)
(`git commit -s`) or to sign a contributor licence agreement once. This section
will say which before we accept outside contributions.

By contributing, you agree that your contribution is licensed under this
repository's licence, the Apache License 2.0 with the Commons Clause License
Condition v1.0 (see [LICENSE](LICENSE)).

## Reporting bugs and security problems

Open bugs and feature requests as [GitHub issues](README.md#community-and-support),
using the templates. Report security problems privately, as
[SECURITY.md](SECURITY.md) explains; never in a public issue.

## Code of Conduct

Everyone taking part follows our [Code of Conduct](CODE_OF_CONDUCT.md).
