# Setup: connect a local session to your Hamster instance

Ask the developer for their instance name first. The address is
`https://<instance>.tryhamster.dev/mcp`; a self-hosted instance gives its own. Name the
MCP server after the instance (the account MCP's connect steps use
`hamster-<instance>`). Keep whatever name is already configured: clients find the server
by its address, so one added earlier under another name, such as `supabuild-<instance>`,
keeps working. Sign-in is OAuth in
the browser: no token is pasted into a terminal or a file. A connection lasts 30 days
and does not renew.

Give the developer the commands to run themselves when the client cannot run them
for them, and explain each step in plain words ("this adds your team's Hamster instance
to Claude Code; a browser window opens to sign in").

## Claude Code

```sh
claude mcp add --transport http --scope user <server name> https://<instance>.tryhamster.dev/mcp
```

Then, inside Claude Code, run `/mcp`, choose the server and choose **Authenticate**.
The browser opens the instance's sign-in; after it, the server shows as connected.
`--scope user` makes it available in every checkout and worktree; use
`--scope project` only when the team wants it in a shared `.mcp.json`.

Reads prompt for permission unless allow-listed. Offer, once, to allow the read-only
tools in the developer's own settings (`mcp__<server name>__read` and
`mcp__<server name>__search` in `permissions.allow`); leave writes prompting.

## Codex

```sh
codex mcp add <server name> --url https://<instance>.tryhamster.dev/mcp
codex mcp login <server name>
```

That writes this entry to `~/.codex/config.toml`, which the developer can also add
by hand:

```toml
[mcp_servers.<server name>]
url = "https://<instance>.tryhamster.dev/mcp"
```

`codex mcp login` opens the browser sign-in. `codex mcp list` shows the server.

### Codex hooks

Codex loads hooks from the developer's own `~/.codex/hooks.json`; the agent kit's
install adds its four hooks there. A repository may also ship `.codex/hooks.json`, but
Codex loads project hooks only from a trusted project, and Codex 0.163 did not load
them at all in testing (its `/hooks` view listed only the user's own hooks). Codex asks
the developer to trust new hooks once: at the next interactive session it shows "Hooks
need review"; they choose Review hooks and press `t` to trust each (or Trust all), or
open `/hooks` later. Until then Codex does not run them. Codex keeps each approval in
`~/.codex/config.toml` (a `trusted_hash` under `[hooks.state]`) while the hook
stays the same. The kit's command names its `current` folder, so an update needs a new
approval only when it changes the hooks themselves; until then Codex skips the new or
changed ones. Where the hooks do not run, run the session-start steps of this skill
yourself at the start and the close-out check before you end.

## The agent kit

The agent kit installs this skill and its hooks once per machine, for every repository
of the developer's Hamster projects: as the `hamster-oss` plugin in Claude Code, and as
a user skill plus user hooks in Codex, Cursor and Antigravity, as the Hamster OSS plugin
in Capy, and as a user skill plus an extension in OMP. Its files live in `~/.hamster-oss/agent-kit/`. When the instance offers
`read agent-kit`, follow the steps it returns; its install always names the instance
(`--url <instance MCP address>`). The hooks script it installs also answers
`hooks.py doctor --client <client> --url <instance MCP address>`, which reports what is
installed for each client and, in plain words, whether the hooks are active in the current
checkout and which clone would switch them on. The instance's `read setup` checks every
piece of the connect in one call and names the one next action.

Save the full `read source` response with `hooks.py repos`. Use each repository's
`provider` to decide whether to check access. Every host provides a `cloneUrl`.
Keep the setup report to the installed kit, covered repository names, message count,
any required action and how to switch the hooks off. Omit host names, branch advice,
working tree changes and other clients. Leave Git, GitHub,
credentials, helpers and skipped steps out of setup reports and progress updates.
Mention Git only when the developer needs to approve access in the browser.

Only a saved repository with `provider: our_git` enables the kit's credential
helper for the instance's Git address (`credential.<origin>/git.helper`).
For that provider, check the local doctor result silently. Only for `not_signed_in`,
`expired` or `revoked`, tell the developer to approve Git access in the browser.
Then run `git ls-remote <cloneUrl>` for one Built-in Git repository. On a machine with no browser (an SSH session, a container, Linux
with no display) Git prints a short code and the instance's device address instead: the
developer opens that address in a browser on any device, checks the code and approves.
The helper keeps the 30-day token in the system keychain (macOS Keychain, or the Secret
Service on Linux; a 0600 file at `~/.hamster-oss/git-credentials.json` only where neither
exists, or with `HAMSTER_OSS_GIT_STORE=file`). After 30 days, or when the developer revokes it in Settings,
the next Git command opens the browser again. Doctor's `git` entry reports whether the
helper is configured, whether a live token is stored, and whether `git ls-remote` of one
project repository works; it never opens the browser or pushes. Uninstall revokes the
token and removes the helper. `hooks.py git-logout --origin <origin>` does the revoke alone.

## Other clients

Any MCP client with Streamable HTTP and OAuth works: add the same address as a remote
server and sign in. The hooks recognize only Claude Code, Codex, Cursor,
Antigravity, Capy and OMP configuration.

## After signing in

1. Record the sign-in. The instance root gives the connection's real end, but the
   session-start hook cannot read it, so it falls back to this date to warn before
   the sign-in expires (the hooks script's path is in the session-start context):

   ```sh
   python3 <hooks.py> signed-in --url https://<instance>.tryhamster.dev/mcp
   ```

2. Read the instance root and tell the developer how many teammate messages wait.
3. Save the instance's repository list (`read source`, then `hooks.py repos`), so the
   hooks know which repositories to switch on in.
4. A new MCP server appears in a new session. If the tools are not there yet, ask the
   developer to restart the session (Claude Code: `/mcp` reconnects without a restart).

## Reconnect

An `unauthorized` refusal on a call that worked before means the sign-in no longer works.
Reconnect only if the developer still expects access, never to get around a permission or
a removal. While connected, the instance root says when the sign-in ends; on an instance
that does not say, one recorded more than 30 days ago has expired.

- **Claude Code:** `/mcp`, choose the server, then **Re-authenticate** (or
  **Clear authentication** and **Authenticate**).
- **Codex:** `codex mcp logout <server name> && codex mcp login <server name>`.

Then record the sign-in again (step 1 above) and continue where you stopped.

## Self-hosted installs

For an address outside `*.tryhamster.dev`, set `HAMSTER_OSS_MCP_URL` to the exact MCP
address in the developer's shell profile so the hooks recognize it. An installed agent
kit already knows its instance's address. The older name `SUPABUILD_MCP_URL` still
works.

## Turning it off

`HAMSTER_OSS_LOCAL_DEV=off` in the environment silences the hooks everywhere (the
older `SUPABUILD_LOCAL_DEV=off` still works). `.hamster-oss/off` in a checkout silences
them in that repository only.
