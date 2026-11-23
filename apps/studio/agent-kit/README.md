# Agent kit

The agent kit is the generic hamster-oss skill, its session hooks and the Claude Code
and Codex settings that load them, as one versioned bundle each Hamster instance serves,
filled in with that instance's MCP address. A person's own agent installs it once per
machine, at user level, so it works in every repository of their Hamster projects and
stays silent everywhere else. The design is the decision "Every instance serves its own
agent kit" (`decisions/agent-kit-served-by-each-instance-v2.md`).

oss-system uses this same skill (`.agents/skills/hamster-oss/` is a thin entry point
that adds the repository's own rules) and runs these hooks from its own
`.claude/settings.json` and `.codex/hooks.json` with `--project-hook`.

## Layout

| Path | What it is |
|---|---|
| `skills/hamster-oss/` | The generic skill: `SKILL.md`, `references/` (setup, notes, claims, media), `scripts/media.py` (describes a screenshot before it is shared) and `agents/openai.yaml`. No repository, instance or oss-system path. |
| `scripts/hooks.py` | The session hooks (`start`, `stop`) and `signed-in`, `repos`, `install`, `uninstall`, `doctor`. Standard-library Python 3.9+. |
| `scripts/kit.py` | `install`, `uninstall` and `doctor` for one client, run from a built kit. |
| `scripts/build_kit.py` | Builds the kit for one instance: the folder or tarball the instance serves. |
| `scripts/hooks_test.py` | Tests for all of the above. |
| `claude/` | The Claude Code marketplace (`hamster-oss`) and plugin (`hamster-oss`): its manifest and hooks. The build copies the skill and scripts into the plugin. |
| `codex/hooks.json` | The two Codex hooks, merged into `~/.codex/hooks.json` at install. |

## When the hooks speak

Only in a switched-on repository, outside delivery sandboxes and Chief's workspace
(`IS_SANDBOX=1`, `SYSTEM_AGENT_ROLE`, or a delivery marker file), and unless
`HAMSTER_OSS_LOCAL_DEV=off` (or the older `SUPABUILD_LOCAL_DEV=off`):

1. `.hamster-oss/off` in the checkout: off. `.hamster-oss/on`: on. The older
   `.supabuild/` folder counts too.
2. Otherwise on when one of the repository's git remotes is a project repository of an
   instance in `~/.hamster-oss/agent-kit/instances.json`: for GitHub, `github.com/<fullName>`;
   for Our Git, the instance's own host at `/git/<fullName>`. The agent saves that list
   from `read source` with `hooks.py repos --url <MCP address>`.
3. Otherwise on only with `--project-hook` (a repository that ships the hooks), and the
   project hook stays quiet when the user-level kit is installed for that client.

Where it is on but the client has no MCP server for the matched instance, the start hook
suggests connecting it once and never blocks. Everywhere else it prints nothing.

## Build and install locally

```sh
v=$(python3 apps/studio/agent-kit/scripts/build_kit.py --mcp-url https://<instance>.tryhamster.dev/mcp \
      --out ~/.hamster-oss/agent-kit/pending | python3 -c 'import json,sys; print(json.load(sys.stdin)["version"])')
mv ~/.hamster-oss/agent-kit/pending ~/.hamster-oss/agent-kit/$v
python3 ~/.hamster-oss/agent-kit/$v/scripts/hooks.py install --client claude   # or codex
python3 ~/.hamster-oss/agent-kit/current/scripts/hooks.py doctor --client claude
```

`install --client claude` adds `~/.hamster-oss/agent-kit/current/claude` as the
`hamster-oss` marketplace and installs `hamster-oss@hamster-oss`; `--client codex` copies
the skill to `~/.agents/skills/hamster-oss` and merges the hooks into
`~/.codex/hooks.json`, keeping the person's own hooks. Codex asks the person to approve
new hooks in `/hooks` once.

## How Studio serves it

Studio embeds these files at build time (`apps/studio/server/src/agent_kit.rs`, which lists
them; a Studio test fails when a file here is missing from that list) and serves, without
sign-in:

- `GET /agent-kit/manifest.json`: `version`, `instance` (`name`, `mcpUrl`, `origin`),
  `bundle` (`url`, `sha256`, `bytes`), `clients` and `minimumClient`, with an `ETag`.
- `GET /agent-kit/<version>/agent-kit.tar.gz`: the bundle, immutable.

The bundle is what `build_kit.py` writes for the instance's public MCP address. The version
is `<Studio source revision, 12 characters>+<first 8 hex of the hash over the source
files>`; `kit.json` holds the clients and minimum versions both read. System MCP
`read agent-kit[?client=claude-code|codex]` returns the manifest with the `install`,
`update`, `uninstall` and `doctor` steps, and the `agent-kit` MCP prompt runs them. The
session-start hook checks the manifest at most once a day and offers an update once per new
version; a new Studio release with the same kit files is not an update.

## Test

```sh
python3 -I apps/studio/agent-kit/scripts/hooks_test.py
```
