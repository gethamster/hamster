# System CLI

`system` is the command-line application for installation and component integration. Its main entrypoint, local commands, and help live here. The existing `system-setup` package in `packages/system` builds the executable and owns reusable orchestration; worker and admission binaries belong to Delivery.

## Local development

`cargo dev` needs no cloud account. With no model setting it starts with no
installation model, and Studio asks you to connect a provider and choose Chief's
model on first sign-in, as a Standalone install does (an API key, a Claude or
ChatGPT subscription, or a local model).

To run Chief and delivery sandboxes on AWS Bedrock with your own AWS sign-in
instead, through a model broker the stack runs on this machine as hosted installs
do, name the AWS profile you sign in with in `~/.config/supabuild/dev.env` (every
checkout reads it) or a checkout's `.env`, and sign in before you start. Bedrock is
the default whenever an AWS sign-in is configured:

```sh
# ~/.config/supabuild/dev.env
AWS_PROFILE=<your profile>   # `aws configure list-profiles` lists them
```

```sh
aws sso login --profile <your profile>
```

The profile needs `bedrock:InvokeModel` and `bedrock:InvokeModelWithResponseStream`
on the model (by default `us.anthropic.claude-sonnet-4-6` in `us-west-2`;
`DEV_BEDROCK_MODEL_ID` and `DEV_BEDROCK_REGION` choose others). Only the broker
process gets the credential: the AWS CLI hands it the profile's short-lived keys
as they are needed, and nothing is copied into the stack's files. Keys exported in
the shell (`AWS_ACCESS_KEY_ID` and the rest) work instead of a profile. A missing
or expired sign-in stops a Bedrock `cargo dev` before it builds anything and says
which command signs in again. `DEV_MODEL_PROVIDER=bedrock` asks for Bedrock
explicitly; `DEV_MODEL_PROVIDER=none` asks for the first-run choice even with AWS
configured. A model chosen in Studio on a start without one stays saved and outranks
Bedrock or OpenRouter on a later start; that start says so and names the Settings
choice that hands Chief to the installation model.

To use OpenRouter instead, set `DEV_MODEL_PROVIDER=openrouter` and your own key in
`MODEL_BROKER_INSTALL_OPENROUTER_API_KEY`; the stack then serves
`particle-ai/particle-1`, as hosted OpenRouter installs do. With that key set on a
Bedrock stack, it serves only Jev chat decisions.

The pinned Zitadel image comes from the public `ghcr.io/gethamster/zitadel` and
needs no registry sign-in; `SYSTEM_DEV_ZITADEL_REPOSITORY` names another repository
that serves the same digest, which may need its own `docker login`. When Docker
cannot pull the image, `cargo dev` stops with `the identity service did not start:
docker run failed (exit 125)`.

To push, point `origin` at Foundry and sign Git in with your own Git credential:

```sh
git remote set-url origin https://foundry.tryhamster.com/git/gethamster/oss-system.git
```

With the Hamster OSS agent kit installed, its Git helper signs Git in on the first
`git fetch` or `git push`: it opens the browser once and keeps the credential in
your keychain. On a machine with no browser it prints a code to enter at
<https://foundry.tryhamster.com/device> from any other device. Without the kit,
create a Git credential in Hamster under Settings → Agents → Git connections and
store it with your system's credential helper:

```sh
git config --global credential.https://foundry.tryhamster.com/git.username hamster-oss
git config --global credential.https://foundry.tryhamster.com/git.helper osxkeychain
```

The next `git fetch` or `git push` asks once for the password: paste the `hog_`
credential. It lasts at most 30 days; then Git asks again. An access token made
on Foundry's older Git sign-in page keeps working until that page is retired.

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
gateway behind the tenant's private sandbox access, the Studio API and web app
(with live reload), Chief's host process and the sandbox lifecycle owner with its
private ingress. Local runs the cloud path: the owner, Studio and the agent reach
OpenShell only through sandbox access, each with its own tenant Zitadel principal,
and sandbox access asks Studio to authorize every operation. Only sandbox access
holds the gateway's operator certificate; sandboxes are still local Docker containers. Chief serves members from
its team workspace sandbox, and each started thread gets its own delivery
sandbox (ADR 0005/0006). Every Chief session belongs to a project and runs
in that project's workspace, so model access stays in the sandboxes. When ready it opens Studio and prints the local
founder's sign-in. Ctrl-C stops the processes and the slot's containers. Data, sandboxes and grants persist
across runs.

Sandbox images are keyed by their inputs: the build recipe, the System files it
copies, its build arguments and, for the agent bundle, the Adam source. An image
whose `dev.supabuild.inputs` label matches is reused (even from another slot's tag)
instead of rebuilt. A change to any input rebuilds it.

`cargo dev up --no-sandboxes` is the quick start for checks that need no sandbox:
Studio, Postgres, sign-in, RustFS, Chief and the System MCP start, and sandbox
images, the OpenShell gateway, sandbox access and the lifecycle owner are skipped. Setup and source paths over the MCP work.
Anything that places a sandbox (threads, Discovery, Delivery, team workspaces) and
provider sign-in or GitHub App access held by sandbox access fails until you restart
without the option.

The first start provisions Zitadel with
[the installation identity helper](../studio/deploy/identity/README.md): a
dedicated database in the stack's PostgreSQL and one container on
`127.0.0.1:28783` (in slot 0; see below), with its state under `identity/` in the state directory.
The fixture's founder and teammate get verified password accounts there, linked
to their Studio users; `cargo dev login [--teammate]` prints the email and
password. The local launcher makes the founder the instance owner; the teammate
keeps ordinary member access. Instance model defaults are managed in
Settings → Inference (under Instance) → Models and use providers connected for the entire instance.
Setting the identity variables (`SYSTEM_*_IDENTITY_FILE` and the
`STUDIO_ZITADEL_*`/`STUDIO_OIDC_*` settings from another helper's `backend.env`)
in your shell or `.env` uses that identity service instead.

Requires Docker (OrbStack or Docker Desktop) and Node. On first run it downloads
the signed native OpenShell 0.1.11-system.17 component that local installs use
(Mac arm64 and Linux x86_64), verifying its catalog digest. It carries the CLI,
the P384 gateway, the Docker compute driver the gateway starts from its own
directory, and the verified sandbox and supervisor runtime images, which the
launcher loads into Docker, so no registry login is needed.
The tools live in a versioned state directory. `SUPABUILD_OPENSHELL_BIN` can select
an explicit directory containing all three tools at that qualified version and
its `runtime-images` bundle; an older binary on `PATH` is not selected.
For local gateway development, `SUPABUILD_OPENSHELL_GATEWAY` can select a gateway
binary independently while keeping the pinned CLI; put a matching
`openshell-driver-docker` beside it. The launcher reports its actual development
version; this does not change the release pin.
`SUPABUILD_OPENSHELL_SUPERVISOR_IMAGE` selects a local supervisor image for testing
matching gateway/supervisor changes. Use a task-specific tag or image digest;
without this override, the launcher uses the pinned release image.
The launcher also builds the Linux sandbox agent and compiled definitions from
the checkout, packages them with the release bundle format, and supplies the
bundle to the lifecycle owner. Unchanged bundles are verified and reused.

Settings come from a gitignored `.env` in the System checkout, the usual
Rust convention (read with `dotenvy`), then from `~/.config/supabuild/dev.env`;
copy `.env.example` to start. Variables already set in your shell take precedence,
then `.env`; sandboxes only ever see placeholders.

The first start enrolls the local tenant (`local-team`) with sandbox access using
a local provisioner token, as a Standalone install does: a random token made once
in the stack's state (`access-provisioner-token`, owner-only), which loopback
sandbox access accepts in its local profile only. It never leaves the machine.

A stack created before sandbox access placed its sandboxes in the old
`supabuild-dev` workspace without placement authority; run `cargo dev reset` once.

- `AWS_PROFILE` (or `DEV_MODEL_PROVIDER=openrouter`): the optional installation model
  for Chief and delivery sandboxes; see above. Without one, the provider connected in
  Studio serves them. Studio meters each call with the stack's finite
  local budget, and sandboxes reach the model only through the lifecycle owner's
  relay to the broker, never with the credential.
Connect Claude, Codex, Cursor, or API credentials in **Settings → Inference → Connections**.
For an explicitly authorized local Codex import, start the stack with
`SYSTEM_TEAM_IMPORT_CODEX=/absolute/path/to/auth.json cargo dev up --no-open`.
The loopback team fixture imports that file for its founder through the provider
registry; it never discovers credentials automatically. The private fixture
receipt makes restarts idempotent, and the credential stays out of the checkout.
Normal installations retain their browser sign-in flow.
Choose **Just me** for private threads or **Entire instance** for shared access
(an installation administrator is required). OpenShell stores the credentials
and owns subscription refresh. `cargo dev help`
lists the other commands (`login`, `status`, `reset`).

`STUDIO_SANDBOX_PREVIEW_URL` set in your shell or `.env` offers thread agents
`team.preview` (`preview_open`), so a thread can declare the app it runs. The
local stack runs no preview runtime, so a thread's preview link does not open.

Threads work on code in their own sandbox. Without any setup, each thread gets
the example application as a local git repository at `/sandbox/app` and delivers
on a branch there. To work on real repositories, give the stack a GitHub App:
`cargo dev github-app` creates one with a single click on GitHub (add
`--org <org>` to own it there, and `--public` when GitHub accounts other than
its owner install it) and writes its settings to `.env`. A platform App shared by
hosted Studios is instead created once with `--origin https://<shared domain>`,
the one shared callback's origin, and its key goes only to sandbox access
(`distribution/cloud/README.md`). A team can
instead share one App's settings through its secret store. Then, in Studio
Settings, an organization manager installs the App and chooses each project's
repositories under GitHub, and each member connects their own GitHub account so
the branches and pull requests their threads open are authored by them. Threads
clone the project's repositories into `/sandbox/repos`; sandboxes only ever hold
credential placeholders. Add `SUPABUILD_DEV_GITHUB_IN_ACCESS=1` to run the App as
hosted tenants do: the stack's sandbox access then holds it, and Studio receives
none of its settings and learns the App from sandbox access.

Set `SUPABUILD_DEV_OUR_GIT=1` in `.env` to also run an Our Git for the stack, in
the same shape as an own instance and a hosted tenant: Studio serves `/git/` and
starts the Git service (WALGIT) as its own child process. `cargo dev` downloads
the pinned Git service package for this machine from the System releases with the
GitHub CLI (`gh auth login` first; macOS on Apple silicon only today) and checks
its digest. The repositories are in the `supabuild-dev-our-git` bucket of the
stack's RustFS. Git 2.47 or newer must be on `PATH`. If the bundled GNU sort
requires a newer macOS, the Git service uses `gsort` from `PATH`. Install it
with `brew install coreutils` if needed. The stack can run without Our Git. Choose
**Our Git** under a project's **Source** settings to create a
repository or pick one, and its threads clone and push to it. Sandboxes cannot
reach Studio's loopback address, and an Our Git credential may not go to a
loopback address. A small edge (`supabuild-dev-our-git-edge`) therefore publishes
on this machine's private LAN address at port 28691 (plus the slot offset) and
passes only `/git/` to Studio. The edge is recreated when that address changes,
and Our Git is skipped when the machine has none. The local fixture records the
service origin and updates
active connections to that same service after an address change, preserving their
repository IDs and history. External provider connections are not rewritten.
Its tokens are generated into `our-git/tokens.json` in the
state directory. To use another Our Git host, set `STUDIO_OUR_GIT_URL`,
`STUDIO_OUR_GIT_ALLOWED_IPS`, and the `STUDIO_OUR_GIT_*_TOKEN` settings instead.
Add `STUDIO_GIT_AUTH_URL` (that host's loopback `/_auth/me`), the two
`STUDIO_GIT_*SERVICE_PRINCIPALS_JSON` lists and `STUDIO_OUR_GIT_MEMBER_TOKEN` for
Studio to serve `/git/` in front of it, as an install that runs its own Git service
does.
A stack that ran the earlier `supabuild-dev-our-git` container starts with no
repositories: that container is removed and its data volume is kept, not moved.
Docker must reach the published address; check firewall rules if threads cannot clone.

Studio Signals settings supplied through `STUDIO_SIGNALS_URL` and
`STUDIO_BACKEND_CREDENTIALS_JSON` are retained in the private state file `studio-integrations.json`. Subsequent
starts reuse them across checkouts; explicit environment or `.env` settings
override the retained values. Keep this file private and outside Git. Project
bindings and provider selections remain in the existing database. The sender list in
`STUDIO_HOSTED_FEEDBACK_SENDERS_JSON` is retained in `studio-integrations.json`
as well, so the hosted feedback route stays on in later starts after the variable is
unset. To turn it off, remove that key from `studio-integrations.json`; setting it to an
empty value keeps the route on and makes it answer `unavailable`.

Private state lives in `~/.local/share/supabuild/dev` (override with
`SUPABUILD_DEV_HOME`), never in the checkout. Ports are loopback-only in the
28xxx range, away from the 18xxx qualification candidates. `cargo dev` is a
development stack: it does not qualify a release or replace the runbooks.

### Several stacks on one machine

`SUPABUILD_DEV_SLOT=N` (1 to 9) runs another stack beside the default one,
for example from a second worktree. Slot 0 is the default and uses the ports
and names above. Slot N:

- adds N×1000 to every port: Studio web `localhost:28765` becomes
  `localhost:29765` in slot 1, Postgres `25432` becomes `26432`;
- adds `-N` to every Docker and OpenShell name: containers and volumes
  (`supabuild-dev-1-postgres`), the identity network, the container label
  (`supabuild.dev-1=1`), the gateway (`supabuild-dev-1`), the sandbox workspace
  (`local-team-1`) and the image tags;
- keeps its state in `~/.local/share/supabuild/dev-N`, unless
  `SUPABUILD_DEV_HOME` is set.

Set the same slot for every command of that stack, for example
`SUPABUILD_DEV_SLOT=1 cargo dev status` (it lists the slot's ports) and
`SUPABUILD_DEV_SLOT=1 cargo dev reset`. A command touches only its own slot's
processes, containers, volumes and sandboxes.

Each `cargo dev` start writes the checkout's path to `checkout` in its slot's
state directory. It then cleans up after deleted worktrees: another slot whose
recorded checkout no longer exists, and whose Studio and gateway are not
running, is reset like `cargo dev reset --yes` and its state directory is
removed. It prints `Removed slot N: …` for each one. Slots with no recorded
checkout are never touched, and nothing is cleaned up when
`SUPABUILD_DEV_HOME` is set.

The same start also stops the containers of every other idle slot: one whose
Studio and gateway are not listening and whose last `cargo dev` process has
exited, such as a stack that was killed. Their data volumes stay, and that
slot's next start restarts them. Running and starting slots are never touched.
Slots share one copy of each sandbox base image archive under
`~/.local/share/supabuild/shared/base-images`, hard-linked into each slot.

### Reaching the stack from hosted MCP clients

ChatGPT, Grok and other hosted clients connect to the System MCP from their own
clouds, and MCP Events webhooks only go to public HTTPS receivers. To test them
against a local stack, put the web port behind an HTTPS tunnel and give the
stack that origin:

```sh
cloudflared tunnel --url http://127.0.0.1:28765 --http-host-header localhost:28765
SUPABUILD_DEV_PUBLIC_ORIGIN=https://<name>.trycloudflare.com cargo dev
```

Use the slot's web port (`28765` plus N×1000). Studio, its OAuth metadata, the
MCP resource (`<origin>/mcp`) and the identity service's sign-in redirects then
use the tunnel origin. `--http-host-header` keeps the web dev server's host
check satisfied. Only a bare `https://` origin is accepted; anything else falls
back to `http://localhost`.

A slot keeps the origin it was first started with: the identity service refuses
to start with a different one ("studio_origin differs from the persisted
installation"). A quick tunnel's name changes every time it starts, so keep the
tunnel running for the whole test, or start a fresh slot with the new origin.
A named Cloudflare tunnel gives a stable hostname that survives restarts.

`cargo dev` enables local webhook receivers at `http://localhost`, `http://127.0.0.1`
and IPv6 loopback addresses, so MCP Events can be evaluated without a public tunnel.
It sets `STUDIO_DEV_WEBHOOKS=loopback` only for its Studio process. Studio honors
that setting only with a loopback bind and local public origin. Normal installations
retain HTTPS/public-address checks; challenge verification, signatures, DNS address
checks, redirect refusal and retry behavior still apply locally.

## Installation commands

From the repository root, run `cargo run --locked --bin system -- --help`. Installed commands retain their existing behavior. `system resources export DIRECTORY` exports the embedded Compose, Helm, and example resources without needing a checkout. Private installation state must remain outside the entire source checkout.

Install the complete published product with `system install`. Use `system status`, `system stop`, and `system start` for its recorded lifecycle. See [the installation guide](../../docs/install.md) for credentials, supported platforms, and offline installation.

### Dependency preparation services

New thread environments use the standard image. Repository dependencies are
prepared independently as reusable cache artifacts; there is no project image
recipe or `snapshot` command. A missing or failed preparation service leaves
ordinary installation available.

Native catalog assembly retains the Linux Releases worker as the verified
`preparation-worker` artifact input and the controller as the frozen `sre` source
input. The Studio package carries these resources with System's owned module.
Its initializer binds the actual installed standard-image ID and archive hash,
generates private service authority, and starts the preparation API/controller
outside thread environments. Image bindings refresh at startup, while project
and thread identities remain unchanged.

`cargo dev` provisions the tools automatically from the exact Releases and SRE
revisions in `distribution/dependency-preparation/sources.json`. It first reuses
a matching verified installed kit, then builds missing host/Linux workers in its
owned tools cache. Docker runs the pinned Linux build outside thread environments;
customer repositories supply no recipe. Module packages contain only the owned
implementation files. Missing source authentication or unavailable Docker reports
an actionable reason while ordinary installation remains available.

An installation-level `SUPABUILD_PREPARATION_INSTALLATION` override can point at
an already provisioned tool binding. Contributor-only
`SUPABUILD_PREPARATION_RELEASES_SOURCE` and `SUPABUILD_PREPARATION_SRE_SOURCE` may
supply local clones of the exact pinned revisions before those revisions are
published. They never relax commit verification.
