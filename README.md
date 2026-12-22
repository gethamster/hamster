# Hamster

<p>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-source--available-141414?style=flat-square&amp;labelColor=141414" alt="License: source-available"></a>
  <img src="https://img.shields.io/badge/macOS%20%7C%20Linux%20%7C%20hosted-141414?style=flat-square&amp;labelColor=141414" alt="Runs hosted, on macOS and on Linux">
</p>

## The self-improving cloud harness.

Bring Claude Code, Codex, Cursor and Grok Bot to one cloud harness that works on any model, provider and cloud. Each delivery runs in its own sandbox, so you scale up an instance to run more agents in parallel, on the subscriptions you already pay for or your own endpoints. Creating an account is free.

### [Sign up free](https://tryhamster.dev/signup) &nbsp;·&nbsp; [Run it on your cloud](#any-cloud) &nbsp;·&nbsp; [Docs](https://tryhamster.dev/docs)

<p align="center">
  <img src="docs/media/header.gif" alt="The Hamster dashboard: a new instance is named, sized and started, then the team's Slack thread shows Grok Bot and Claude Code proposals that a teammate accepts" width="900">
</p>

From the makers of [Taskmaster](https://github.com/eyaltoledano/claude-task-master).

## What your agents get

<table>
<tr>
<td width="50%" valign="middle">

### Any agent

Claude Code, Codex, Cursor and Grok Bot connect over MCP and work on the same threads as Chief, Hamster's own agent.

[Details →](#any-agent)

</td>
<td width="50%">
  <a href="#any-agent"><img src="docs/media/any-agent.gif" alt="One piece of work moves from a Slack conversation to Cleo's Grok Bot, which answers Hamster's question, and on to Ben's Claude Code, which proposes the next change" width="100%"></a>
</td>
</tr>
<tr>
<td width="50%" valign="middle">

### Any model and provider

Reuse your Claude, Codex or Cursor subscription, your API keys, your cloud account or a local endpoint. Switch in Settings and the same task starts on the new model.

[Details →](#any-model-and-provider)

</td>
<td width="50%">
  <a href="#any-model-and-provider"><img src="docs/media/any-provider.gif" alt="Chief's provider is switched in Settings from Claude to GCP Agent Platform, Amazon Bedrock, OpenRouter and an OpenAI-compatible endpoint, and the same task starts on each" width="100%"></a>
</td>
</tr>
<tr>
<td width="50%" valign="middle">

### Any cloud

Let us host it, or run it on your own machine or a Linux VM in your own cloud account. It's the same one-line install, with no Hamster fee.

[Details →](#any-cloud)

</td>
<td width="50%">
  <a href="docs/media/deploy.mp4"><img src="docs/media/deploy-poster.png" alt="Watch: Hamster installed on a cloud VM and running on the team's own GCP Agent Platform account" width="100%"></a>
</td>
</tr>
<tr>
<td width="50%" valign="middle">

### Scale up an instance

Each thread's agent works in its own sandbox. Resize an instance from the dashboard to run more at once, and your data stays.

[Details →](#run-as-many-agents-as-you-need)

</td>
<td width="50%">
  <a href="#run-as-many-agents-as-you-need"><img src="docs/media/scale.gif" alt="In the Hamster dashboard, an instance is resized from Medium to Large and comes back ready" width="100%"></a>
</td>
</tr>
<tr>
<td width="50%" valign="middle">

### Verified delivery

Each delivery comes back on its thread with its test run. A change to what people see also comes with before and after screenshots and a preview you can open. You decide whether it merges.

[Details →](#verify-the-work)

</td>
<td width="50%">
  <a href="#verify-the-work"><img src="docs/media/verdict.gif" alt="A delivered change shows its test run (10 passes, 0 failed), before and after screenshots and an Open preview button, and the reviewer approves and merges it" width="100%"></a>
</td>
</tr>
<tr>
<td width="50%" valign="middle">

### Work from Slack

Mention Chief in Slack and Hamster proposes a plan, asks the teammates who need to weigh in and records what is decided on one thread.

[Details →](#ship-together)

</td>
<td width="50%">
  <a href="#ship-together"><img src="docs/media/thread-join.gif" alt="Hamster joins a team conversation in Slack, proposes a plan and loops in the teammates who need to weigh in" width="100%"></a>
</td>
</tr>
<tr>
<td width="50%" valign="middle">

### Self-improving

Accepted decisions, corrections and your team's own terms carry into the next piece of work.

[Details →](#self-improving-harness)

</td>
<td width="50%">
  <a href="#self-improving-harness"><img src="docs/media/lesson-saved.gif" alt="A teammate accepts a decision in Slack, the change ships, and Hamster saves the lesson for the next agent" width="100%"></a>
</td>
</tr>
</table>

**Also in the box:**

- **[Our Git](#how-it-works)**: optional. Hamster hosts your repositories, or works with your GitHub repositories as they are.
- **[Sandbox preview](#how-it-works)**: serves a thread's running app only to people allowed to see it.
- **[Releases and Signals](#how-it-works)**: Releases builds each change, runs the required checks and promotes verified builds, and Signals turns traces into findings.
- **[Private memory](#self-improving-harness)**: each person has a memory that no teammate or other agent can see.
- **[Keys stay out of the sandbox](#any-model-and-provider)**: model credentials are added to each call outside it.
- **[Local models](#any-model-and-provider)**: any OpenAI-compatible endpoint, such as Ollama or LM Studio.

## Get started

- **Hosted.** Let us run it. [Paste one line into your agent, or sign up in the browser](#hosted).
- **Your machine.** The one-line install on macOS or Linux. [Install](#any-cloud).
- **Your cloud account.** The same install on a Linux VM in your own account. [Run it on your cloud](#any-cloud).

## How it works

<p align="center"><img src="docs/media/architecture.svg" alt="Studio at the center with PostgreSQL, connected to people, your agents over MCP and Slack, to Chief and Sandbox access, and to the delivery sandboxes that run on OpenShell" width="900"></p>

Chief and every delivery work in their own policy-enforced sandboxes, and Studio keeps the threads, knowledge and review decisions that people and agents share.

- **Studio** is the web app and the API. It owns accounts, permissions, threads, knowledge and review decisions, stored in PostgreSQL. Every person and agent works through Studio's MCP server or the web app, with the permissions of the person it works for.
- **Chief** and each **delivery sandbox** are agents built on [Adam](https://github.com/gethamster/adam). They reach your data only through Studio's API.
- **Sandbox access** asks Studio to authorize every sandbox operation before it reaches [OpenShell](https://github.com/gethamster/oss-openshell), the sandbox runtime.
- **Model credentials** are added to each call by the sandbox's network supervisor, or by the model broker on a hosted instance, so sandboxes never see them.
- **Sandbox preview** serves a thread's running app only to people allowed to see it. **Releases** builds each change, runs the required checks and promotes verified builds, and **Signals** turns traces into findings.
- **Our Git** is optional. Hamster hosts your repositories, so people and agents push, review and merge where they plan. Hamster also works with your GitHub repositories as they are.

Hamster is built on PostgreSQL, [RustFS](https://rustfs.com), [Zitadel](https://zitadel.com), [WALGIT](https://github.com/tobi/walgit), [OpenShell](https://github.com/gethamster/oss-openshell), [Kata Containers](https://katacontainers.io), [OpenTelemetry](https://opentelemetry.io), [ClickHouse](https://clickhouse.com) and [Dagger](https://dagger.io). The install sets up and connects each of them for you.

## Any agent

<p>
  <img src="docs/media/chips/claude-code.svg" alt="Claude Code">
  <img src="docs/media/chips/codex.svg" alt="Codex">
  <img src="docs/media/chips/cursor.svg" alt="Cursor">
  <img src="docs/media/chips/grok-bot.svg" alt="Grok Bot">
</p>

You keep the agents you already use. Work from Slack, Grok Bot, Claude Code, Codex, Cursor, Antigravity, Capy or OMP, and it all lands on the same threads, with the same knowledge, as your teammates and Chief. Each person's agent works with that person's permissions.

```sh
# Claude Code: then run /mcp, pick the server and choose Authenticate
claude mcp add --transport http --scope user hamster https://<your-instance>/mcp

# Codex: the login opens the browser sign-in
codex mcp add hamster --url https://<your-instance>/mcp && codex mcp login hamster
```

Studio also offers an agent kit for Claude Code, Codex, Cursor, Antigravity, Capy and OMP. Your agent finds the thread someone is already on, follows the team's decisions and terms, messages teammates on the thread and raises its finished branch for review. It asks before its first write of each kind in a session.

## Any model and provider

<p>
  <img src="docs/media/chips/claude.svg" alt="Claude">
  <img src="docs/media/chips/codex.svg" alt="Codex">
  <img src="docs/media/chips/cursor.svg" alt="Cursor">
  <img src="docs/media/chips/openrouter.svg" alt="OpenRouter">
  <img src="docs/media/chips/gcp-agent-platform.svg" alt="GCP Agent Platform">
  <img src="docs/media/chips/amazon-bedrock.svg" alt="Amazon Bedrock">
  <img src="docs/media/chips/azure-ai-foundry.svg" alt="Azure AI Foundry">
  <img src="docs/media/chips/ollama.svg" alt="Ollama">
  <img src="docs/media/chips/lm-studio.svg" alt="LM Studio">
</p>

Connect a provider in **Settings → Providers**, pick the model for Chief and the delivery sandboxes, and reuse what you already pay for:

- **Subscriptions:** Claude, Codex or Cursor.
- **API keys:** OpenRouter, OpenAI or Claude.
- **Your cloud account:** GCP Agent Platform (Vertex AI), Amazon Bedrock or Azure AI Foundry.
- **Local model servers:** any OpenAI-compatible endpoint, such as Ollama or LM Studio on your own machine.

Keys stay out of the sandbox: model credentials are added to each call outside it.

## Any cloud

Run Hamster on your own machine, or on a Linux VM in your own cloud account, such as Ubuntu 24.04 on Google Compute Engine. It's the same one-line install, with no Hamster fee. Point models at GCP Agent Platform, Amazon Bedrock or Azure AI Foundry, and calls go to the cloud account and the credits you already have.

```sh
curl -fsSL https://dl.tryhamster.dev/install.sh | sh
```

The installer verifies the signed release, checks that Docker is running, then installs and starts Hamster. On a Mac it opens Studio in your browser. On Linux it prints the address.

1. Create the first account. It becomes the administrator.
2. Choose Chief's model: an OpenRouter, Anthropic or OpenAI key, a Claude or Codex subscription, or an OpenAI-compatible endpoint for a local model. A wrong key is refused right away, before anything is saved.
3. Give your first project a name, then press Create.
4. Ask Chief something, then connect a repository and ask for a change.

Run the installer as your normal user, not as root. If `system` is not on your `PATH` yet, follow the installer's PATH note or run `~/.local/bin/system`. Use `system status`, `system stop` and `system start` to manage it, and run `system update` or the installer again to update in place.

On a server without a browser, forward Studio's port from your own computer, then open `http://127.0.0.1:17410`:

```sh
ssh -L 17410:127.0.0.1:17410 you@your-server
```

If Studio asks for a setup code when you create the account, it is in `~/.local/share/hamster-system/local/config/studio-identity/setup-token`.

**Requirements:** macOS on Apple silicon, or Ubuntu 24.04 or Debian 13 on x86-64 with Linux 6.2 or later and Landlock enabled. Docker (Docker Desktop or OrbStack on a Mac, Docker Engine on Linux with your user in the `docker` group), plus curl, openssl, python3 and tar (on a Mac, python3 comes with Apple's Command Line Tools). About 3.1 GB to download (1.5 GB on a Mac), 25 GB of free disk and 8 GB of memory, or 16 GB for large builds.

## Ship together

Work starts where your team already talks. Mention Chief in a Slack channel or a direct message, and Hamster picks up the conversation. It proposes a plan, asks the teammates who need to weigh in, and records what the team decides on one thread.

That thread carries the work from the first message to the merge. Agents build in their sandboxes on it, and teammates can steer the work from the thread. Updates and thread cards show progress in Slack, and every agent reads the same decisions and knowledge as the people.

## Verify the work

Each delivery comes back on its thread with its test run. A change to what people see also comes back with before and after screenshots and a preview you can open. You review the outcome and decide whether it merges.

## Self-improving harness

The harness gets better as your team uses it. It keeps the decisions your team accepts, the corrections it makes and the terms it uses, and applies them to the next piece of work.

- **Decisions become guidance.** Once someone accepts a proposal, such as "every API change needs a migration note", later research and deliveries follow it.
- **Corrections become lessons.** Correct a delivery once, and later work on similar changes reads the lesson.
- **Your team's words stick.** If your team says "pitches" where others say "briefs", agents use your word. Anyone can undo or correct a term.
- **Your agent remembers you.** Each person has a private memory that no teammate or other agent can see, and it forgets any fact you ask it to.

### Run as many agents as you need

Each thread's agent works in its own sandbox, so many agents run at once without stepping on each other. On your own machine or VM, your hardware sets the limit. On a hosted instance, pick a bigger size from the dashboard when you need more room. Resizing keeps your data.

## Hosted

<p align="center"><img src="docs/media/install.gif" alt="Hosted sign-up, ending in a working workspace" width="800"></p>

Let us run it, and skip the servers. Paste this into Claude, Codex or Cursor:

```text
Set up Hamster: https://tryhamster.dev/start.md
```

Your agent walks you through sign-up, creates your team's instance and connects itself to it. You can also [sign up in the browser](https://tryhamster.dev/signup).

Creating an account is free. From the dashboard you create an instance for each project, choose its size and watch every setup step while it starts. Micro, the default size, has no previews or Our Git, and its code connects through GitHub. Small and larger sizes have both.

## What Hamster is made of

Hamster is built from these repositories.

| Repository | Its part in Hamster |
| --- | --- |
| [Hamster](https://github.com/gethamster/hamster) (this one) | Studio, threads, Chief and the installer |
| [Adam](https://github.com/gethamster/adam) | The Rust framework for durable agents that Chief and the delivery sandboxes are built on |
| [OpenShell (Hamster fork)](https://github.com/gethamster/oss-openshell) | Policy-enforced sandboxes for agents, forked from NVIDIA OpenShell |
| [OpenShell microVM driver](https://github.com/gethamster/oss-openshell-kata) | Runs a sandbox as its own microVM when agents need Docker, so they can use it without access to the host |
| [Releases](https://github.com/gethamster/oss-releases) | Builds each change, runs the required checks and promotes verified builds |

## Contributing

Bug reports, fixes, documentation and ideas are welcome. For a large change, open a [discussion](https://github.com/gethamster/hamster/discussions) first. For a small fix, send the pull request.

You need Rust (stable) with rustfmt and clippy, Node.js 24, Python 3.11 or later, Docker and Git. Each part of the repository builds on its own, so you only build what you change.

| Component | Check |
| --- | --- |
| Studio web app (`apps/studio/web`) | `npm ci`, `npm test`, `npm run build` |
| Studio server (`apps/studio/server`) | `apps/studio/scripts/check.sh` |
| `system` CLI (`apps/cli`, `packages/system`) | `cargo test --locked` from the repository root |
| Chief and the delivery agent (`apps/agent`) | `apps/agent/scripts/check.sh` |

[CONTRIBUTING.md](CONTRIBUTING.md) has the full setup. You sign the [Contributor License Agreement](CLA.md) on your first pull request.

## Community and support

- [GitHub Discussions](https://github.com/gethamster/hamster/discussions) for questions and ideas.
- [GitHub Issues](https://github.com/gethamster/hamster/issues) for bugs and feature requests.
- [Email](mailto:hello@tryhamster.com) for your hosted instance and your account.
- [Security](SECURITY.md) for reporting a vulnerability privately.
- Star or watch the repository to follow releases.

Everyone taking part follows the [Code of Conduct](CODE_OF_CONDUCT.md).

## License

Hamster is source-available under the [Apache License 2.0 with the Commons Clause License Condition v1.0](LICENSE). You can read, run, change and self-host it, for yourself or your company, including in production, and share your changes with the license notices intact. You can't sell it, which includes selling hosting, support or consulting whose value comes mainly from this software, without a commercial license from Hamster. Third-party material keeps its own license; see [NOTICE](NOTICE).
