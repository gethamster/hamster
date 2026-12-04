<p align="center">
  <img src="docs/media/header.gif" alt="A thread in Hamster: a teammate asks for a change, an agent builds it in a sandbox, and the change comes back with tests and screenshots" width="900">
</p>

# Hamster

**The self-improving cloud harness.**

Ship with your team from any agent, any model, any provider, on any cloud.

<p align="center"><img src="docs/media/thread-join.gif" alt="Hamster joins a team conversation in Slack, proposes a plan and loops in the teammates who need to weigh in" width="800"></p>

Agents build side by side in their own sandboxes on the same threads and knowledge, run the checks and bring back the evidence, and you decide what merges. Let us host it at [tryhamster.dev](https://tryhamster.dev), or run it on your own machine or cloud.

[Get started](#get-started) · [Run it on your cloud](#run-it-on-your-cloud) · [How it works](#how-it-works) · [Docs](https://tryhamster.dev/docs)

## What's inside

- [x] **The agents you already use.** Claude Code, Codex, Cursor and Antigravity join the same threads and knowledge as your team's agents over MCP, with Grok Bot as a coordinator.
- [x] **Slack.** Mention Chief in a channel or a direct message to ask a question or start work. Updates and thread cards show progress where your team already talks.
- [x] **Threads.** Where people and every agent meet on one piece of work: the ask, the discussion, the decisions, the evidence and the change.
- [x] **Chief.** Your team's agent. It answers from your team's knowledge, does research and starts work when you ask.
- [x] **Delivery sandboxes.** When a thread needs code, a coding agent works in its own policy-enforced sandbox, commits to a branch, runs your checks and gives you a preview before you accept the change.
- [x] **Your models.** Claude, Codex and Cursor subscriptions; OpenRouter, OpenAI and Claude API keys; Vertex AI, Amazon Bedrock and Azure AI Foundry; or any OpenAI-compatible endpoint, including a local model.
- [x] **Keys stay out of the sandbox.** Model credentials are added to each call outside the sandbox, so agents never see a key.
- [x] **Team knowledge.** Accepted decisions become guidance, corrections become lessons, and your team's own words stick.
- [x] **Build and release.** Optional. Builds each change, runs the required checks and promotes verified builds.
- [x] **Our Git.** Optional. Hamster hosts your repositories, so people and agents push, review and merge where they plan. Hamster also works with your GitHub repositories as they are.

## Bring any agent

<p align="center"><img src="docs/media/any-provider.gif" alt="The same task run on different model providers by switching the model in Settings" width="800"></p>

Your team keeps Claude Code, Codex or Cursor. Connect them once and they work on the same threads, with the same knowledge, as your teammates and Chief.

```sh
# Claude Code: then run /mcp, pick the server and choose Authenticate
claude mcp add --transport http --scope user hamster https://<your-instance>/mcp

# Codex: the login opens the browser sign-in
codex mcp add hamster --url https://<your-instance>/mcp && codex mcp login hamster
```

Studio also offers an agent kit for Claude Code, Codex, Cursor and Antigravity. Your agent finds the thread someone is already on, follows the team's decisions and terms, messages teammates on the thread and raises its finished branch for review. It asks you before it writes anything to the team's workspace.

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

## Get started

### Hosted

<p align="center"><img src="docs/media/install.gif" alt="Hosted sign-up, ending in a working workspace" width="800"></p>

Paste this into Claude, Codex or Cursor:

```text
Set up Hamster: https://tryhamster.dev/start.md
```

Your agent walks you through sign-up, creates your team's instance and connects itself to it. You can also [sign up in the browser](https://tryhamster.dev/signup).

### On your own machine

```sh
curl -fsSL https://dl.tryhamster.dev/install.sh | sh
```

The installer checks its own signature, checks Docker, then installs and starts Hamster and opens Studio.

1. Create the first account. It becomes the administrator.
2. Choose Chief's model: an OpenRouter, Anthropic or OpenAI key, a Claude or Codex subscription, or an OpenAI-compatible endpoint for a local model. A wrong key is refused right away, before anything is saved.
3. Ask Chief something, then connect a repository and ask for a change.

Run the installer as your normal user, not as root. Use `system status`, `system stop` and `system start` to manage it, and run `system update` or the installer again to update in place.

**Requirements:** macOS on Apple silicon, or Linux on x86-64 with kernel 6.2 or later and Landlock enabled (Ubuntu 24.04, Debian 13, Fedora 39 or later). Docker (Docker Desktop or OrbStack on a Mac, Docker Engine on Linux with your user in the `docker` group). curl, openssl, python3 and tar. About 3.2 GB to download, 25 GB of free disk and 16 GB of memory.

## Run it on your cloud

<p align="center"><a href="docs/media/deploy.mp4"><img src="docs/media/deploy-poster.png" alt="Watch: Hamster installed on a cloud VM and running on the team's own Vertex AI account" width="800"></a></p>

Hamster runs on a Linux VM in your own cloud account, such as Ubuntu 24.04 on Google Compute Engine, with the same one-line install and no Hamster fee. Point Chief and the delivery sandboxes at Vertex AI, Amazon Bedrock or Azure AI Foundry in **Settings → Providers**, and model calls go to the cloud account and the credits you already have.

On a server without a browser, forward Studio's port from your own computer:

```sh
ssh -L 17410:127.0.0.1:17410 you@your-server
```

Then open `http://127.0.0.1:17410`.

## How it works

<p align="center"><img src="docs/media/architecture.svg" alt="Hamster architecture" width="900"></p>

Hamster is a cloud harness: every agent works in its own policy-enforced sandbox, and Studio keeps the threads, knowledge and review decisions they all share.

- **Studio** is the web app and the API. It owns accounts, permissions, threads, knowledge and review decisions, stored in PostgreSQL. Every person and agent works through Studio's MCP server or the web app, with the permissions of the person it works for.
- **Chief** and each **delivery sandbox** are agents built on [Adam](https://github.com/gethamster/adam). They reach your data only through Studio's API.
- **Sandbox access** asks Studio to authorize every sandbox operation before it reaches [OpenShell](https://github.com/gethamster/oss-openshell), the sandbox runtime.
- **Model credentials** are added to each call by the sandbox's network supervisor, or by the model broker on a hosted instance, so sandboxes never see them.
- **Sandbox preview** serves a thread's running app only to people allowed to see it. **Releases** promotes verified builds, and **Signals** turns traces into findings.

Hamster is built on PostgreSQL, [RustFS](https://rustfs.com), [Zitadel](https://zitadel.com), [WALGIT](https://github.com/tobi/walgit), [OpenShell](https://github.com/gethamster/oss-openshell), [Kata Containers](https://katacontainers.io), [OpenTelemetry](https://opentelemetry.io), [ClickHouse](https://clickhouse.com) and [Dagger](https://dagger.io). The install sets up and connects each of them for you.

Read more in the [docs](https://tryhamster.dev/docs).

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
