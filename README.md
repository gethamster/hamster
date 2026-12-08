# Hamster OSS

[![Licence: Apache-2.0 with Commons Clause](https://img.shields.io/badge/licence-Apache--2.0%20%2B%20Commons%20Clause-blue)](LICENSE)
[![Platforms: macOS arm64 · Linux x86_64](https://img.shields.io/badge/platforms-macOS%20arm64%20%C2%B7%20Linux%20x86__64-lightgrey)](#quickstart)

**Hamster OSS is a self-hosted workspace where your team and its coding agents
plan, build and ship together.**

> [!TIP]
> **Hosted:** if you would rather not run it yourself, use
> [Hamster at tryhamster.dev](https://tryhamster.dev). We run it for you.

Work happens in **threads**. A thread follows one piece of work from start to
end, with its brief, discussion, decisions, evidence and changes. People and
agents work on the same thread from wherever they are:

- **people**, in the Hamster web app, Slack or Microsoft Teams;
- **agent sessions on your own computer**: Claude Code, Codex, Cursor or
  Antigravity, with Grok Bot as a coordinator that starts and follows them;
- **team agents**: Chief, the Slack and Teams bots, Dots (from ChatGPT) or Duet
  (from Claude);
- **delivery sandboxes**, where a coding agent makes the change;
- **any other agent or process that speaks MCP**.

You review each change and decide whether it merges. Everything runs on your own
machine or server, with the models you choose.

<!-- TODO(Max): add a screenshot of a thread in Hamster here (Chief on the left, delivery progress and preview on the right). -->

## What you get

- **The coding agent you already use, on the team.** A native plugin, delivered
  over MCP, connects Claude Code, Codex, Cursor or Antigravity. Install it once,
  and your agent works on the same threads, with the same knowledge, as your
  teammates, Chief and the delivery agents.
- **Hamster OSS in Slack.** Mention Chief in a channel or a direct message to
  ask a question or start work. Questions, decisions and teammates' messages
  reach you in Slack, and thread cards show progress where your team already
  talks.
  Work started from Slack reports back in that same Slack thread.
- **Chief, the team's agent.** It answers from your team's knowledge, does
  research, and starts work when you ask for it.
- **Delivery sandboxes.** When a thread needs code, a coding agent works in its
  own policy-enforced sandbox. It commits to a branch, runs the checks and gives
  you a preview to try before you accept the change.
- **Your models.** Connect Claude, Codex or Cursor subscriptions, or API keys.
  Credentials stay outside the sandboxes.

## It gets better the more your team uses it

- **Decisions become guidance.** Once a person accepts a proposal, such as "every
  API change needs a migration note", later research and deliveries look it up
  and follow it.
- **Corrections become lessons.** If you correct a delivery, or a result shows a
  better way, the agent saves a lesson, and later deliveries on similar work read
  it.
- **Your team's words stick.** If your team says "pitches" where others say
  "briefs", Hamster OSS learns that in the background from conversations,
  threads, changes and code, and agents use your word. People can undo or correct
  any term, and learning can be paused for a project.
- **Your agent remembers you.** Tell it "summarise decisions as tables" and it
  keeps that in a private memory. It also picks up facts from your own private
  conversations in the background, and forgets any fact you ask it to. No
  teammate or other agent can see your memory.

## Optional: go all in

You do not need any of this. Hamster OSS works with your GitHub repositories as
they are. Teams that want Hamster OSS to run more of their delivery can also
turn on:

- **Build and release.** A pipeline made for the speed agents work at. It builds
  each change, runs the required checks and promotes verified builds to your
  environments.
- **Managed Git (Our Git).** Hamster OSS hosts your repositories itself, so
  people and agents push, review and merge in the same place they plan.

## Quickstart

Run the installer as your normal user, not as root or with `sudo`: it refuses
root, because its database does.

On Linux, use Linux 6.2 or later with Landlock enabled. Ubuntu 24.04 and
Debian 13 are supported today. The sandboxes need Landlock version 3, and the installer checks for
it before it downloads anything. It refuses older kernels, such as the 6.1 kernel
of Debian 12, and WSL1. If the kernel is new enough but Landlock is off, add
`landlock` to the kernel's `lsm=` boot parameter, reboot and run the installer
again.

### Install

```sh
curl -fsSL https://dl.tryhamster.dev/install.sh | sh
```

The script downloads the signed `system` command-line tool and checks its
signature, checks that Docker is usable, then installs and starts Hamster OSS,
with Chief's and the delivery sandboxes on your Docker. On a Mac it opens
Hamster in your browser; on Linux it prints its address. Then:

1. Create the first account. It becomes the administrator of your installation.
2. Choose Chief's model. Hamster asks once: an OpenRouter key, an Anthropic or
   OpenAI key, a Claude or ChatGPT subscription, or a local model through an
   OpenAI-compatible endpoint. It checks a key with its provider before saving
   it. A local model server such as Ollama works at its own address, for example
   `http://127.0.0.1:11434/v1`. You can skip this step and add a model later:
   open **Settings → Inference** under Instance, connect one on **Connections**,
   then choose Chief's model on **Models**.
3. Give your first project a name, then press Create.
4. Ask Chief something, then connect a repository and ask Chief for a change.

On a server without a browser, forward Hamster's port from your own computer
first, for example `ssh -L 17410:127.0.0.1:17410 you@server`, then open
`http://127.0.0.1:17410`. Whenever the browser does not open automatically (on
Linux, over SSH, with `SYSTEM_NO_OPEN=1`, or from a non-interactive shell), read
the one-time setup code from
`~/.local/share/hamster-system/local/config/studio-identity/setup-token` and
paste it on the account-creation page (or open
`http://127.0.0.1:17410/#setup=<code>`).

Useful options: pass flags to the piped script with `sh -s --` (for example
`curl -fsSL https://dl.tryhamster.dev/install.sh | sh -s -- --track early-release --prefix ~/hamster`),
or set `SYSTEM_TRACK=<name>`, `SYSTEM_PREFIX=<dir>` (default `~/.local`),
`SYSTEM_SKIP_INSTALL=1` (install only the CLI), or `SYSTEM_NO_OPEN=1` (keep the
browser closed).

If `system` is not on your `PATH` yet, follow the installer's PATH note or run
`~/.local/bin/system` directly. Run `system status`, `system stop` and
`system start` to manage the installation afterwards. Data and configuration live in
`~/.local/share/hamster-system/local`. To uninstall, on a Mac first run
`launchctl bootout gui/$(id -u) ~/Library/LaunchAgents/dev.hamster.system.updates.*.plist`
and delete that file. Then run `system stop`, remove
`~/.local/share/hamster-system/local` and `~/.local/bin/system`, and run
`rmdir ~/.local/share/hamster-system`. If the installer added a
`# Added by the System installer` line to `~/.zprofile` or `~/.profile`, delete
it and the `export PATH` line under it. Hamster's images stay in Docker until
you remove them: `docker images` lists `hamster-local/sandbox`,
`ghcr.io/nvidia/openshell/sandbox` and
`ghcr.io/nvidia/openshell/supervisor`; remove each with
`docker image rm <IMAGE ID>`.

### Self-hosting for a team

The default install listens on `http://127.0.0.1:17410` for local use. To run
Hamster OSS for a team on your own HTTPS domain behind a reverse proxy, set
`STUDIO_PUBLIC_ORIGIN` in a private configuration file, route both the app and
OIDC endpoints at your reverse proxy, and invite teammates from **Settings →
People → Invitations**; see
[docs/install.md](docs/install.md#self-hosting-on-your-own-domain) and
[Invite the team](docs/install.md#invite-the-team).

### Update

Hamster OSS updates itself, and `system update` updates it now.

**Installed before 21:30 UTC on 3 December 2026? Re-run the one-line installer.**
The tool installed then, on Linux or a Mac, cannot take newer releases: it refuses
them with "authored agent owner changes require an explicit migration". The
installer updates Hamster OSS in place and keeps your data. Newer tools hand a
release they cannot apply to that release's own updater, so they update by themselves.

## How it works

```mermaid
flowchart TD
    people["People<br/>browser, Slack, Teams"] --> thread
    locals["Local agent sessions<br/>Claude Code, Codex, Cursor, Antigravity,<br/>Grok Bot as coordinator"] -- MCP --> thread
    team["Team agents<br/>Slack and Teams bots, Dots, Duet"] --> thread
    others["Any MCP agent<br/>or process"] -- MCP --> thread
    chief["Chief<br/>team workspace sandbox"] -- joins --> thread
    delivery["Delivery sandbox<br/>when a thread needs code"] -- joins --> thread
    thread(["Thread<br/>one piece of work: decisions, evidence, changes"]) --- studio["Studio<br/>web app and API, PostgreSQL"]
    studio --> access["Sandbox access<br/>authorizes every sandbox operation"]
    access --> openshell["OpenShell<br/>sandbox runtime"]
    openshell -. runs .-> chief
    openshell -. runs .-> delivery
    studio --> broker["Model broker<br/>holds model credentials"]
    studio --> services["Sandbox preview, Releases, Signals"]
```

- **Studio** is the web app and the API that owns accounts, permissions, threads,
  knowledge and review decisions, stored in PostgreSQL. Every participant reads
  and adds to a thread through Studio's MCP server or web app, with the
  permissions of the person it works for.
- **Chief** and each **delivery sandbox** are agent applications built on
  [Adam][adam]. They run in sandboxes and reach your data only through Studio's
  API, with the permissions of the person they work for.
- **Sandbox access** stands between the agents and [OpenShell][openshell], the
  sandbox runtime. It asks Studio to authorize every sandbox operation. Hamster
  OSS installs turn off OpenShell's upstream usage telemetry.
- **The model broker** holds model credentials, so sandboxes never see them.
  **Sandbox preview** serves a thread's running app only to people allowed to see it.
- **Releases** promotes verified artifacts, and **Signals** turns telemetry into
  findings and incidents.

## Built on great open-source software

Hamster OSS stands on the work of these projects, and we are grateful to the
people who build them. The one-command install sets up and connects each of
them for you, so there is nothing to put together yourself.

- [PostgreSQL](https://www.postgresql.org) stores accounts, threads, knowledge
  and decisions.
- [RustFS](https://rustfs.com) is the S3-compatible storage for files, media
  and knowledge.
- [Zitadel](https://zitadel.com) handles sign-in for people and services.
- [WALGIT](https://github.com/tobi/walgit) is the Git server behind Our Git.
- [OpenShell](https://github.com/ai-openshell/openshell) runs the sandboxes
  that Chief and delivery agents work in.
- [Kata Containers](https://katacontainers.io) runs a sandbox as its own small
  virtual machine on Linux, so agents can use Docker inside it.
- [OpenTelemetry](https://opentelemetry.io) carries traces and logs from Hamster
  OSS's services.
- [ClickHouse](https://clickhouse.com) and
  [ClickStack](https://clickhouse.com/docs/clickstack/overview) store and
  search that telemetry for Signals.
- [Dagger](https://dagger.io) builds Hamster OSS's own releases, and your
  changes when you turn on build and release.

## Repository layout

| Directory | What it holds |
| --- | --- |
| `apps/studio` | Studio: the React web app (`web`) and the Rust API server (`server`) |
| `apps/agent` | Chief and the delivery agent, built on Adam |
| `apps/studio/agent-kit` | The kit that connects Claude Code, Codex, Cursor, Antigravity and Grok Bot to an instance, with the `hamster-oss` skill |
| `apps/cli`, `packages/system` | The `system` command-line tool: install, update, local development |
| `packages/sandbox-access` | Authorizes and carries sandbox operations to OpenShell |
| `packages/model-broker` | Makes model calls with credentials the sandboxes never see |
| `packages/sandbox-preview` | Serves authorized previews of a thread's app |
| `discovery`, `delivery`, `releases`, `signals`, `sandboxes`, `foundations` | Deployment resources for each component |
| `distribution`, `contracts` | How components are assembled, and the interfaces between them |
| `docs` | Design notes, decision records and operating guides |

## Related repositories

Hamster OSS is built from four repositories:

| Repository | What it is |
| --- | --- |
| [Hamster OSS][repo] (this one) | Studio, threads, Chief and the installer: where people and agents work together |
| [Adam][adam] | The Rust agent framework Chief and delivery sandboxes are built on |
| [OpenShell (Hamster fork)][openshell] | Policy-enforced sandboxes for agents, forked from NVIDIA OpenShell |
| [OpenShell microVM driver][microvm] | Runs a sandbox as its own microVM, so agents can use Docker inside it |

## Join a thread from your own agent

Connect Claude Code, Codex or another MCP client to your instance. Use
`http://127.0.0.1:17410/mcp` for a default local install, or replace the address
with your hosted or custom-domain instance:

```sh
# Claude Code: then run /mcp, pick the server and choose Authenticate
claude mcp add --transport http --scope user hamster https://<your-instance>/mcp
# Codex: the login opens the browser sign-in
codex mcp add hamster --url https://<your-instance>/mcp && codex mcp login hamster
```

Hamster also offers an **agent kit** for Claude Code, Codex, Cursor and
Antigravity, and for Grok Bot as a coordinator. Once your client is connected
over MCP, ask your agent to install the Hamster agent kit (it reads the setup
steps from your instance). It installs the connection and
**`hamster-oss`**, a skill that teaches your agent to work with the team:

- **Find the right thread.** Before writing code, it checks whether someone is
  already on the same work and joins that thread, or asks Chief to open one.
- **Work the team's way.** It reads the decisions, lessons and terms that apply.
- **Bring others in.** It can ask Chief for research or new work, and message
  teammates on the thread, where everyone on it sees the exchange.
- **Show its work.** It posts progress, screenshots, lessons and design choices
  as it goes, and raises the finished branch as a change for review.

Your agent asks you before it writes anything to the team's workspace.

### Hear from the team, and act on it

Your agent does not have to keep asking for news. It can receive events through
a webhook, or through an MCP subscription in clients that support MCP events:
when a teammate messages you (`message.updated`); when something happens on a
thread you follow, such as someone joining, a proposal, a decision, a change
raised, merged or rejected, or the thread finishing (`thread.activity`); when a
Discovery ask reports progress or its result (`discovery.updated`); and when a
question waits for your answer (`decision.requested`). Clients that show MCP App
cards, such as ChatGPT and Claude, show threads, decisions and messages as cards.

An agent that hears what happens on a thread can also act on it, so your team
can automate its own next steps. For example, when a change merges, an agent can
ask Chief to start the next step on the same thread.

## Development

See [CONTRIBUTING.md](CONTRIBUTING.md) for the development setup, the checks to
run and how to send a change. In short: install Rust (stable), Node 24,
Python 3 and Docker, then build and test the component you are changing, for
example the Hamster web app:

```sh
npm --prefix apps/studio/web ci
npm --prefix apps/studio/web test
npm --prefix apps/studio/web run build
```

> [!NOTE]
> The complete local stack (`cargo dev`) still needs a Google Cloud project for
> models and an identity image we do not publish yet. Building and testing each
> component does not. CONTRIBUTING.md says exactly what works today.

### Where this repository lives

The team develops Hamster OSS in its own Git and mirrors it to this GitHub
repository. Pull requests we accept on GitHub are synced both ways, so they
reach the team's Git too.

## Community and support

- **Questions and ideas:** [GitHub Discussions][discussions].
- **Bugs and feature requests:** [GitHub Issues][issues]. Please use the templates.
- **Security problems:** report them privately, as [SECURITY.md](SECURITY.md)
  explains. Do not open a public issue.
- Everyone taking part follows our [Code of Conduct](CODE_OF_CONDUCT.md).

## Licence

Hamster-authored work in this repository is **source-available** under the
[Apache License 2.0 with the Commons Clause License Condition v1.0](LICENSE).
The Commons Clause restricts selling the software, as the licence defines it.
This combination is not an OSI-approved open-source licence.

Third-party and upstream material keeps its own licence and copyright notice; see
[NOTICE](NOTICE). Licences already granted for earlier versions remain in effect.

### What this means for you

- **Can I use it at work?** Yes. You can read, run, change and self-host it, for
  yourself or for your company, including in production.
- **Can I change it and share my changes?** Yes, under the same licence. You can
  also contribute changes back to this repository.
- **What can't I do?** Sell it. That includes selling hosting, support or
  consulting whose value comes entirely or mainly from this software, without a
  commercial licence from Hamster.
- **I want to offer it commercially.** Contact us at max@tryhamster.com about
  a commercial licence.

<!-- Repository addresses. When a repository is renamed, change it here. -->
[repo]: https://github.com/gethamster/hamster
[adam]: https://github.com/gethamster/adam
[openshell]: https://github.com/gethamster/oss-openshell
[microvm]: https://github.com/gethamster/oss-openshell-kata
[discussions]: https://github.com/gethamster/hamster/discussions
[issues]: https://github.com/gethamster/hamster/issues
