<p align="center">
  <img src="docs/media/header.gif" alt="The Hamster dashboard: a new instance is named, sized and started, then the team's Slack thread shows Grok Bot and Claude Code proposals that a teammate accepts" width="900">
</p>

# Hamster

**The self-improving cloud harness.**

Ship with your team from any agent, any model, any provider, on any cloud.

Hamster is a cloud harness for your team's agents. It starts a sandbox for each piece of work, runs many at once, and keeps the threads, decisions and knowledge your team shares. The sandboxes it starts are your team's harness, and any agent can use it from anywhere: Claude Code, Codex, Cursor and Grok Bot connect over MCP and work on the same threads as Chief, your team's agent. Let us host it at [tryhamster.dev](https://tryhamster.dev), or run it on your own machine or cloud.

From the makers of [Taskmaster](https://github.com/eyaltoledano/claude-task-master).

[Hosted](#hosted) · [Run it on your cloud](#any-cloud) · [How it works](#how-it-works) · [Docs](https://tryhamster.dev/docs)

## How it works

<p align="center"><img src="docs/media/architecture.svg" alt="Hamster architecture" width="900"></p>

Every agent works in its own policy-enforced sandbox, and Studio keeps the threads, knowledge and review decisions they all share.

- **Studio** is the web app and the API. It owns accounts, permissions, threads, knowledge and review decisions, stored in PostgreSQL. Every person and agent works through Studio's MCP server or the web app, with the permissions of the person it works for.
- **Chief** and each **delivery sandbox** are agents built on [Adam](https://github.com/gethamster/adam). They reach your data only through Studio's API.
- **Sandbox access** asks Studio to authorize every sandbox operation before it reaches [OpenShell](https://github.com/gethamster/oss-openshell), the sandbox runtime.
- **Model credentials** are added to each call by the sandbox's network supervisor, or by the model broker on a hosted instance, so sandboxes never see them.
- **Sandbox preview** serves a thread's running app only to people allowed to see it. **Releases** builds each change, runs the required checks and promotes verified builds, and **Signals** turns traces into findings.
- **Our Git** is optional. Hamster hosts your repositories, so people and agents push, review and merge where they plan. Hamster also works with your GitHub repositories as they are.

Hamster is built on PostgreSQL, [RustFS](https://rustfs.com), [Zitadel](https://zitadel.com), [WALGIT](https://github.com/tobi/walgit), [OpenShell](https://github.com/gethamster/oss-openshell), [Kata Containers](https://katacontainers.io), [OpenTelemetry](https://opentelemetry.io), [ClickHouse](https://clickhouse.com) and [Dagger](https://dagger.io). The install sets up and connects each of them for you.

## Any agent

<p align="center"><img src="docs/media/any-agent.gif" alt="One piece of work moves from a Slack conversation to Cleo's Grok Bot, which answers Hamster's question, and on to Ben's Claude Code, which proposes the next change" width="800"></p>

Your team keeps the agents it already uses. Work from Slack, Grok Bot, Claude Code, Codex, Cursor or Antigravity, and it all lands on the same threads, with the same knowledge, as your teammates and Chief. Each person's agent works with that person's permissions.

```sh
# Claude Code: then run /mcp, pick the server and choose Authenticate
claude mcp add --transport http --scope user hamster https://<your-instance>/mcp

# Codex: the login opens the browser sign-in
codex mcp add hamster --url https://<your-instance>/mcp && codex mcp login hamster
```

Studio also offers an agent kit for Claude Code, Codex, Cursor and Antigravity. Your agent finds the thread someone is already on, follows the team's decisions and terms, messages teammates on the thread and raises its finished branch for review. It asks you before it writes anything to the team's workspace.

## Any model and provider

<p align="center"><img src="docs/media/any-provider.gif" alt="Chief's provider is switched in Settings from Claude to GCP Agent Platform, Amazon Bedrock, OpenRouter and an OpenAI-compatible endpoint, and the same task starts on each" width="800"></p>

Connect a provider in **Settings → Providers**, pick the model for Chief and the delivery sandboxes, and reuse what you already pay for:

- **Subscriptions:** Claude, Codex or Cursor.
- **API keys:** OpenRouter, OpenAI or Claude.
- **Your cloud account:** Vertex AI, Amazon Bedrock or Azure AI Foundry.
- **Local model servers:** any OpenAI-compatible endpoint, such as Ollama or LM Studio on your own machine.

Keys stay out of the sandbox. Model credentials are added to each call outside it, so agents never see a key.

## Any cloud

<p align="center"><a href="docs/media/deploy.mp4"><img src="docs/media/deploy-poster.png" alt="Watch: Hamster installed on a cloud VM and running on the team's own Vertex AI account" width="800"></a></p>

Run Hamster on your own machine, or on a Linux VM in your own cloud account, such as Ubuntu 24.04 on Google Compute Engine. It's the same one-line install, with no Hamster fee. Point models at Vertex AI, Amazon Bedrock or Azure AI Foundry, and calls go to the cloud account and the credits you already have.

```sh
curl -fsSL https://dl.tryhamster.dev/install.sh | sh
```

The installer checks its own signature, checks Docker, then installs and starts Hamster and opens Studio.

1. Create the first account. It becomes the administrator.
2. Choose Chief's model: an OpenRouter, Anthropic or OpenAI key, a Claude or Codex subscription, or an OpenAI-compatible endpoint for a local model. A wrong key is refused right away, before anything is saved.
3. Ask Chief something, then connect a repository and ask for a change.

Run the installer as your normal user, not as root. Use `system status`, `system stop` and `system start` to manage it, and run `system update` or the installer again to update in place.

On a server without a browser, forward Studio's port from your own computer, then open `http://127.0.0.1:17410`:

```sh
ssh -L 17410:127.0.0.1:17410 you@your-server
```

**Requirements:** macOS on Apple silicon, or Linux on x86-64 with kernel 6.2 or later and Landlock enabled (Ubuntu 24.04, Debian 13, Fedora 39 or later). Docker (Docker Desktop or OrbStack on a Mac, Docker Engine on Linux with your user in the `docker` group). curl, openssl, python3 and tar. About 3.2 GB to download, 25 GB of free disk and 16 GB of memory.

## Ship together

<p align="center"><img src="docs/media/thread-join.gif" alt="Hamster joins a team conversation in Slack, proposes a plan and loops in the teammates who need to weigh in" width="800"></p>

Work starts where your team already talks. Mention Chief in a Slack channel or a direct message, and Hamster picks up the conversation: it proposes a plan, asks the teammates who need to weigh in, and records what the team decides on one thread.

That thread carries the work from the first message to the merge. Agents build in their sandboxes on it, anyone can steer, updates and thread cards show progress in Slack, and every agent reads the same decisions and knowledge as the people.

## Verify the work

<p align="center"><img src="docs/media/screenshots-in-thread.gif" alt="Hamster posts progress in the Slack channel with a screenshot of the work attached" width="800"></p>

Every delivery comes back on its thread with the test run, before and after screenshots and a preview you can open. You review the outcome and decide whether it merges.

## Self-improving harness

<p align="center"><img src="docs/media/lesson-saved.gif" alt="A teammate accepts a decision in Slack, the change ships, and Hamster saves the lesson for the next agent" width="800"></p>

The harness gets better as your team uses it. It keeps what your team accepted, corrected and named, and uses it on the next piece of work.

- **Decisions become guidance.** Once someone accepts a proposal, such as "every API change needs a migration note", later research and deliveries follow it.
- **Corrections become lessons.** Correct a delivery once, and later work on similar changes reads the lesson.
- **Your team's words stick.** If your team says "pitches" where others say "briefs", agents use your word. Anyone can undo or correct a term.
- **Your agent remembers you.** Each person has a private memory that no teammate or other agent can see, and it forgets any fact you ask it to.

### Run as many agents as you need

<p align="center"><img src="docs/media/scale.gif" alt="In the Hamster dashboard, an instance is resized from Medium to Large and comes back ready" width="800"></p>

Each thread's agent works in its own sandbox, so many agents run at once without stepping on each other. On your own machine or VM there's no cap by default: you run as many threads at once as your hardware holds, and you can set a sandbox budget if you want one. On a hosted instance, pick a bigger size from the dashboard when you need more room. Resizing keeps your data.

## Hosted

<p align="center"><img src="docs/media/install.gif" alt="Hosted sign-up, ending in a working workspace" width="800"></p>

Let us run it, and skip the servers. Paste this into Claude, Codex or Cursor:

```text
Set up Hamster: https://tryhamster.dev/start.md
```

Your agent walks you through sign-up, creates your team's instance and connects itself to it. You can also [sign up in the browser](https://tryhamster.dev/signup).

Creating an account is free, and saving and verifying your first card adds starter credit without a charge. From the dashboard you add instances, choose each one's size and watch every setup step while it starts.

## What Hamster is made of

Hamster is built from these repositories. All five are public on GitHub.

| Repository | Its part in Hamster |
| --- | --- |
| [Hamster](https://github.com/gethamster/hamster) (this one) | Studio, threads, Chief and the installer |
| [Adam](https://github.com/gethamster/adam) | The Rust framework for durable agents that Chief and the delivery sandboxes are built on |
| [OpenShell (Hamster fork)](https://github.com/gethamster/oss-openshell) | Policy-enforced sandboxes for agents, forked from NVIDIA OpenShell |
| [OpenShell microVM driver](https://github.com/gethamster/oss-openshell-kata) | Runs each sandbox as its own microVM, so agents can use Docker without access to the host |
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

- [GitHub Discussions](https://github.com/gethamster/hamster/discussions). Best for: questions and ideas.
- [GitHub Issues](https://github.com/gethamster/hamster/issues). Best for: bugs and feature requests.
- [Email](mailto:hello@tryhamster.com). Best for: your hosted instance and your account.
- [Security](SECURITY.md). Best for: reporting a vulnerability privately.

Everyone taking part follows the [Code of Conduct](CODE_OF_CONDUCT.md).

## License

Hamster is source-available under the [Apache License 2.0 with the Commons Clause License Condition v1.0](LICENSE). You can read, run, change and self-host it, for yourself or your company, including in production, and share your changes under the same license. You can't sell it, which includes selling hosting, support or consulting whose value comes mainly from this software, without a commercial license from Hamster. Third-party material keeps its own license; see [NOTICE](NOTICE).
