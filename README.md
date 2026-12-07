<p align="center">
  <img src="docs/media/header.gif" alt="The Hamster dashboard: a new instance is named, sized and started, then the team's Slack thread shows Grok Bot and Claude Code proposals that a teammate accepts" width="900">
</p>

# Hamster

**The self-improving cloud harness.**

Ship with your team from any agent, any model, any provider, on any cloud.

Your coding agents stop working alone and start shipping with your team.

From the makers of [Taskmaster](https://github.com/eyaltoledano/claude-task-master).

[Hosted](#hosted) · [Run it on your cloud](#any-cloud) · [How it works](#how-it-works) · [Docs](https://tryhamster.dev/docs)

## How it works

<p align="center"><img src="docs/media/architecture.svg" alt="Hamster architecture" width="900"></p>

Every agent works in its own policy-enforced sandbox. Studio keeps the threads, knowledge and decisions they all share. [Read more](https://tryhamster.dev/docs).

## Any agent

<p align="center"><img src="docs/media/any-agent.gif" alt="One piece of work moves from a Slack conversation to Cleo's Grok Bot, which answers Hamster's question, and on to Ben's Claude Code, which proposes the next change" width="800"></p>

Keep the agents you already use. Slack, Grok Bot, Claude Code, Codex, Cursor and Antigravity all work on the same threads and knowledge as your team.

```sh
# Claude Code: then run /mcp, pick the server and choose Authenticate
claude mcp add --transport http --scope user hamster https://<your-instance>/mcp

# Codex: the login opens the browser sign-in
codex mcp add hamster --url https://<your-instance>/mcp && codex mcp login hamster
```

## Never start over

Hit a limit in Claude Code and pick up in Codex. Every agent reads the same threads, knowledge and decisions, so the next one knows what the last one did, and so does your team.

## Any model and provider

<p align="center"><img src="docs/media/any-provider.gif" alt="Chief's provider is switched in Settings from Claude to GCP Agent Platform, Amazon Bedrock, OpenRouter and an OpenAI-compatible endpoint, and the same task starts on each" width="800"></p>

Reuse what you already pay for: Claude, Codex or Cursor subscriptions, API keys, Vertex AI, Amazon Bedrock, Azure AI Foundry or a local model. Agents never see a key.

## Any cloud

<p align="center"><a href="docs/media/deploy.mp4"><img src="docs/media/deploy-poster.png" alt="Watch: Hamster installed on a cloud VM and running on the team's own Vertex AI account" width="800"></a></p>

Run it on your own machine or your own AWS or GCP account, and use the credits you already have. Same one-line install, no Hamster fee.

```sh
curl -fsSL https://dl.tryhamster.dev/install.sh | sh
```

Requirements and server setup are in the [docs](https://tryhamster.dev/docs).

## Ship together

<p align="center"><img src="docs/media/thread-join.gif" alt="Hamster joins a team conversation in Slack, proposes a plan and loops in the teammates who need to weigh in" width="800"></p>

Mention Chief in Slack and the conversation becomes a thread. Your team and its agents work on it from the first message to the merge.

## Verify the work

<p align="center"><img src="docs/media/screenshots-in-thread.gif" alt="Hamster posts progress in the Slack channel with a screenshot of the work attached" width="800"></p>

Every delivery comes back with the test run, before and after screenshots and a preview. You decide what merges.

## Self-improving harness

<p align="center"><img src="docs/media/lesson-saved.gif" alt="A teammate accepts a decision in Slack, the change ships, and Hamster saves the lesson for the next agent" width="800"></p>

Hamster gets better as your team uses it. What you accept, correct and name carries into the next piece of work.

### Scale up

<p align="center"><img src="docs/media/scale.gif" alt="In the Hamster dashboard, an instance is resized from Medium to Large and comes back ready" width="800"></p>

Each agent works in its own sandbox, so they don't step on each other. Scale up your instance to run more agents at once.

## Hosted

<p align="center"><img src="docs/media/install.gif" alt="Hosted sign-up, ending in a working workspace" width="800"></p>

Let us run it, and skip the servers. Paste this into Claude, Codex or Cursor:

```text
Set up Hamster: https://tryhamster.dev/start.md
```

## What Hamster is made of

| Repository | Its part in Hamster |
| --- | --- |
| [Hamster](https://github.com/gethamster/hamster) (this one) | Studio, threads, Chief and the installer |
| [Adam](https://github.com/gethamster/adam) | The Rust framework for durable agents that Chief and the delivery sandboxes are built on |
| [OpenShell (Hamster fork)](https://github.com/gethamster/oss-openshell) | Policy-enforced sandboxes for agents, forked from NVIDIA OpenShell |
| [OpenShell microVM driver](https://github.com/gethamster/oss-openshell-kata) | Runs each sandbox as its own microVM |
| [Releases](https://github.com/gethamster/oss-releases) | Builds each change, runs the required checks and promotes verified builds |

## Contributing

Fixes, docs and ideas are welcome. Start with [CONTRIBUTING.md](CONTRIBUTING.md), and open a [discussion](https://github.com/gethamster/hamster/discussions) before a large change.

## Community and support

[Discussions](https://github.com/gethamster/hamster/discussions) · [Issues](https://github.com/gethamster/hamster/issues) · [Email](mailto:hello@tryhamster.com) · [Security](SECURITY.md)

## License

Hamster is source-available under the [Apache License 2.0 with the Commons Clause](LICENSE). You can read, run, change and self-host it, and selling it needs a commercial license.
