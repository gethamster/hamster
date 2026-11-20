# Setup: connect a local session to Supabuild

Ask the developer for their instance name first. The address is
`https://<instance>.tryhamster.dev/mcp`; the team's dogfooding instance is `foundry`.
Name the MCP server after the instance. Sign-in is OAuth in the browser: no token is
pasted into a terminal or a file. A connection lasts 30 days and does not renew.

Give the developer the commands to run themselves when the client cannot run them
for them, and explain each step in plain words ("this adds your team's workspace to
Claude Code; a browser window opens to sign in").

## Claude Code

```sh
claude mcp add --transport http --scope user foundry https://foundry.tryhamster.dev/mcp
```

Then, inside Claude Code, run `/mcp`, choose the server and choose **Authenticate**.
The browser opens the instance's sign-in; after it, the server shows as connected.
`--scope user` makes it available in every checkout and worktree; use
`--scope project` only when the team wants it in a shared `.mcp.json`.

Reads prompt for permission unless allow-listed. Offer, once, to allow the read-only
tools in the developer's own settings (`mcp__foundry__read` and
`mcp__foundry__search` in `permissions.allow`); leave writes prompting.

## Codex

```sh
codex mcp add foundry --url https://foundry.tryhamster.dev/mcp
codex mcp login foundry
```

That writes this entry to `~/.codex/config.toml`, which the developer can also add
by hand:

```toml
[mcp_servers.foundry]
url = "https://foundry.tryhamster.dev/mcp"
```

`codex mcp login` opens the browser sign-in. `codex mcp list` shows the server.

### Codex hooks

The repository ships `.codex/hooks.json` with the same session-start and stop hooks
as Claude Code. Codex loads project hooks only from a trusted project, and Codex
0.163 did not load them at all in testing (its `/hooks` view listed only the user's
own hooks). Ask the developer to run `/hooks` in Codex: if the project's
SessionStart and Stop hooks are missing, the session still follows `AGENTS.md`, and
you run the session-start steps of this skill yourself at the start and the
close-out check before you end.

## Other clients

Any MCP client with Streamable HTTP and OAuth works: add the same address as a remote
server and sign in. The hooks only recognize Claude Code and Codex configuration.

## After signing in

1. Record the sign-in. The instance root gives the connection's real end, but the
   session-start hook cannot read it, so it falls back to this date to warn before
   the sign-in expires:

   ```sh
   python3 .agents/skills/local-dev-workflow/scripts/hooks.py signed-in --url https://foundry.tryhamster.dev/mcp
   ```

2. Read the instance root and tell the developer how many teammate messages wait.
3. A new MCP server appears in a new session. If the tools are not there yet, ask the
   developer to restart the session (Claude Code: `/mcp` reconnects without a restart).

## Reconnect

An `unauthorized` or `forbidden` refusal on a call that worked before means the
connection expired. Before that, the instance root says when it ends; on an instance
that does not say, a recorded sign-in older than 30 days means the same.

- **Claude Code:** `/mcp`, choose the server, then **Re-authenticate** (or
  **Clear authentication** and **Authenticate**).
- **Codex:** `codex mcp logout foundry && codex mcp login foundry`.

Then record the sign-in again (step 1 above) and continue where you stopped.

## Self-hosted installs

For an address outside `*.tryhamster.dev`, set `SUPABUILD_MCP_URL` to the exact MCP
address in the developer's shell profile so the hooks recognize it.

## Turning it off

`SUPABUILD_LOCAL_DEV=off` in the environment silences both hooks.
