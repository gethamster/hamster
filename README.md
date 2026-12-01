# Hamster OSS

[![Licence: Apache-2.0 with Commons Clause](https://img.shields.io/badge/licence-Apache--2.0%20%2B%20Commons%20Clause-blue)](LICENSE)
[![Platforms: macOS arm64 · Linux x86_64 · Linux arm64](https://img.shields.io/badge/platforms-macOS%20arm64%20%C2%B7%20Linux%20x86__64%20%C2%B7%20Linux%20arm64-lightgrey)](#quickstart)

**Hamster OSS is a self-hosted workspace where your team and its coding agents
plan, build and ship together.**

Work happens in **threads**. A thread is the record of one idea from start to
end: its brief, discussion, decisions, evidence and changes. Anyone can join a
thread from wherever they work:

- **people**, in the Studio web app, Slack or Microsoft Teams;
- **local agent sessions** on your own computer: Claude Code, Codex, Cursor or
  Antigravity, or Grok Bot as a coordinator that starts and follows them;
- **team agents**, such as Chief, the Slack and Teams bots, Dots (from ChatGPT)
  or Duet (from Claude);
- **delivery sandboxes**, where a coding agent changes the code, runs the checks
  and gives you a preview;
- **any other agent or process that speaks MCP**.

They all read and add to the same thread, so the work keeps one history whoever
does it. The [agent kit](#join-a-thread-from-your-own-agent) teaches your own
agents to work this way. You review each change and decide whether it merges. Everything runs on
your own machine or server, with the models you choose.

<!-- TODO(Max): add a screenshot of a thread in Studio here (Chief on the left, delivery progress and preview on the right). -->

## What you get

- **Chief, the team's agent.** It answers from your team's knowledge, does
  research, and starts work when you ask for it.
- **Threads.** Each idea has one thread with its brief, discussion, decisions,
  evidence and changes. People and agents join it from anywhere and work on it
  together.
- **Delivery sandboxes.** When a thread needs code, its coding agent works in its own
  policy-enforced sandbox. It commits to a branch, runs checks and gives you a
  preview to inspect before you accept the change.
- **Team knowledge and vocabulary.** Decisions, lessons and your team's own
  terms are kept, and later conversations and deliveries use them.
- **Your models.** Connect Claude, Codex or Cursor subscriptions, or API keys.
  Credentials stay outside the sandboxes.
- **Your tools.** Use Hamster OSS from Claude Code, Codex, Cursor or any other
  MCP client, as well as from the Studio web app and Slack.

## It gets better the more your team uses it

- **Decisions become guidance.** When someone proposes a rule or a design choice
  and a person accepts it, it becomes guidance. Later research and deliveries
  look it up and follow it before they start.
- **Lessons carry forward.** When a person corrects delivered work, or a result
  shows a better way, the agent saves a lesson. Later deliveries read the
  lessons that apply to their work.
- **Your team's words are learned.** Hamster OSS learns the names your team uses
  for its own concepts from conversations, threads, changes and code, and agents
  then use those names. It learns in the background; people can undo or correct
  any term, and learning can be paused for a project.
- **Your agent remembers you.** Each person has a private memory of their
  preferences and facts about their work. You can ask it to remember or forget
  something, and it also picks up facts from your own private conversations in
  the background. No teammate or other agent can see it.

## Quickstart

You need macOS on Apple Silicon, or Linux on x86_64 or arm64, with Docker running
and about 1 GB of free disk space.

```sh
curl -fsSL https://dl.tryhamster.dev/install.sh | sh
```

The script downloads the signed `system` command-line tool and checks its
signature, checks that Docker is running, then installs and starts Hamster OSS and
opens Studio in your browser. Then:

1. Create the first account. It becomes the administrator of your installation.
2. Connect a model in **Settings → Providers**: a Claude, Codex or Cursor
   subscription, or an API key.
3. Connect a repository, and ask Chief for a change.

Useful options: `--track <name>` selects a release track, `--prefix <dir>`
changes where the tool is installed (default `~/.local`),
`SYSTEM_SKIP_INSTALL=1` installs only the tool, and `SYSTEM_NO_OPEN=1` keeps the
browser closed. Run `system status`, `system stop` and `system start` to manage the
installation afterwards.

## How it works

```mermaid
flowchart TD
    people["People<br/>browser, Slack, Teams"] --> thread
    locals["Local agent sessions<br/>Claude Code, Codex, Cursor, Antigravity,<br/>Grok Bot as coordinator"] -- MCP --> thread
    team["Team agents<br/>Slack and Teams bots, Dots, Duet"] --> thread
    others["Any MCP agent<br/>or process"] -- MCP --> thread
    chief["Chief<br/>team workspace sandbox"] -- joins --> thread
    delivery["Delivery sandbox<br/>when a thread needs code"] -- joins --> thread
    thread(["Thread<br/>one idea: decisions, evidence, changes"]) --- studio["Studio<br/>web app and API, PostgreSQL"]
    studio --> access["Sandbox access<br/>authorizes every sandbox operation"]
    access --> openshell["OpenShell<br/>sandbox runtime"]
    openshell -. runs .-> chief
    openshell -. runs .-> delivery
    studio --> broker["Model broker<br/>holds model credentials"]
    studio --> services["Sandbox preview, Releases, Signals"]
```

- A **thread** is where everyone working on one idea meets. Studio keeps it, and
  each participant reads and adds to it through Studio's MCP server or web app,
  with the permissions of the person it works for. A delivery sandbox is one kind
  of participant, not the only one.
- **Studio** is the web app and the API that owns accounts, permissions, threads,
  knowledge and review decisions. It stores them in PostgreSQL.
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
| [Hamster OSS][repo] (this one) | Studio, threads, Chief and the installer: where people and agents meet on one idea |
| [Adam][adam] | The Rust agent framework Chief and delivery sandboxes are built on |
| [OpenShell (Hamster fork)][openshell] | Policy-enforced sandboxes for agents, forked from NVIDIA OpenShell |
| [OpenShell microVM driver][microvm] | Runs a sandbox as its own microVM, so agents can use Docker inside it |

## Join a thread from your own agent

Connect Claude Code, Codex or another MCP client to your instance. Replace the
address with your own instance's:

```sh
# Claude Code: then run /mcp, pick the server and choose Authenticate
claude mcp add --transport http --scope user hamster https://<your-instance>/mcp
# Codex: the login opens the browser sign-in
codex mcp add hamster --url https://<your-instance>/mcp && codex mcp login hamster
```

Studio also offers an **agent kit** for Claude Code, Codex, Cursor and
Antigravity, and for Grok Bot as a coordinator. It installs the connection and
**`hamster-oss`**, a skill that teaches your agent to work with the team:

- **Find the right thread.** Before writing code, it checks whether someone is
  already on the idea and joins that thread, or asks Chief to open one.
- **Follow the team's guidance.** It reads the decisions, lessons and terms that
  apply to the work, so it builds the way the team agreed.
- **Bring others in.** It can ask Chief for research or new work, and message
  teammates about the work on the thread, where everyone on it sees the exchange.
- **Show its work.** It posts progress, screenshots, lessons and design choices
  to the thread as it goes, and raises the finished branch as a change for review.

Your agent asks you before it writes anything to the team's workspace.

### Hear from the team, and build on it

Agents and people get updates from their team over MCP, not only by asking. A
connection can receive events through a webhook, or through an MCP subscription
in clients that support MCP events: teammates' messages (`message.updated`),
what happens on the threads it follows (`thread.activity`: who joined, proposals,
decisions, changes raised, merged or rejected, the thread's outcome), progress
and results of Discovery asks (`discovery.updated`), and questions waiting for
an answer (`decision.requested`). In clients that show MCP App cards, such as
ChatGPT and Claude, threads, decisions and messages also appear as cards.

Because any agent can both act on a thread and hear what happens on it, your team
can build its own automations around building, researching and delivering: for
example, an agent that reacts when a change merges, a thread finishes or a
decision is made, and starts the next step.

## Development

See [CONTRIBUTING.md](CONTRIBUTING.md) for the development setup, the checks to
run and how to send a change. In short: install Rust (stable), Node 24,
Python 3 and Docker, then build and test the component you are changing, for
example the Studio web app:

```sh
npm --prefix apps/studio/web ci
npm --prefix apps/studio/web test
npm --prefix apps/studio/web run build
```

> [!NOTE]
> The complete local stack (`cargo dev`) still needs a Google Cloud project for
> models and an identity image we do not publish yet. Building and testing each
> component does not. CONTRIBUTING.md says exactly what works today.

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
[repo]: https://github.com/gethamster/oss-system
[adam]: https://github.com/gethamster/adam
[openshell]: https://github.com/gethamster/oss-openshell
[microvm]: https://github.com/gethamster/oss-openshell-kata
[discussions]: https://github.com/gethamster/oss-system/discussions
[issues]: https://github.com/gethamster/oss-system/issues
