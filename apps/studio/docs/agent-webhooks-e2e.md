# Agent webhooks: local end-to-end test

This runbook checks that Grok Bot and ChatGPT Dots hear about System work through MCP
Events, against a local `cargo dev` stack: questions that need the person, progress while
work runs, and completion. Grok receives events through a webhook set in Studio settings
(a Grok routine). Dots subscribes itself (`events/subscribe`). Both get the same events
and payloads. See [MCP Events](agent-workflow-protocol.md#mcp-events) for the contract.

## What you need

- The `cargo dev` prerequisites in [the CLI README](../../cli/README.md#local-development),
  and about 20 GiB of free disk. A full disk stops Docker and the stack.
- `cloudflared` (`brew install cloudflared`). Hosted clients reach the stack only over
  public HTTPS.
- Grok with routines that have webhook triggers, and the System MCP added as a custom
  remote MCP (Grok Bot or Grok web: qualify the one you ship).
- ChatGPT with Dots and custom MCP connectors (developer mode).
- A Claude Code or Codex subscription for the founder, so delivery threads can change
  code.

## 1. Start the stack behind a tunnel

Pick a free slot (`N` from 1 to 9; `docker ps | grep supabuild-dev` shows the slots in
use). The web port is `28765 + N×1000`; slot 4 uses `32765`.

```sh
cloudflared tunnel --url http://127.0.0.1:32765 --http-host-header localhost:32765
# note the https://<name>.trycloudflare.com it prints, then in another terminal:
SUPABUILD_DEV_SLOT=4 SUPABUILD_DEV_PUBLIC_ORIGIN=https://<name>.trycloudflare.com cargo dev
SUPABUILD_DEV_SLOT=4 cargo dev login      # the founder's email and password
```

Open the tunnel URL and sign in as the founder. Before you start any work, go to
**Settings → Providers → Claude → Sign in** (on this Mac: the sign-in returns to a
`localhost` port). A thread that starts before the subscription is connected cannot code
until its workspace is suspended and woken.

A quick tunnel's name changes every time it starts. When it changes, restart the stack
with the new origin and reconnect both clients.

## 2. Connect Grok Bot

1. In Grok, add a custom remote MCP server: `https://<name>.trycloudflare.com/mcp`.
2. Grok registers itself and opens Studio's consent page: **Connect Grok**, marked
   *Unverified agent*. Choose the project and select **Connect agent**.
3. Ask Grok to call `read` with path `help`. Expect `client: grok`, no webhooks yet, and
   the Grok steps.
4. In Grok, create a routine with a webhook trigger. Copy its URL and token. Give it this
   instruction:
   > Each webhook is a System event (JSON). Tell me `data.summary`. If `data.next` is an
   > `update …/questions/…` call, ask me for the answer, then make that call with my
   > answer as `body` (replace `<key>` with a new unique ID). Otherwise keep me informed.
5. In Studio: **Settings → Agents → Grok → Webhook**. Paste the routine URL and
   `Bearer <routine token>` (if it has one), keep both event kinds and select **Test and
   save**. The routine must receive a `webhook.test` event; otherwise Studio refuses the
   URL and shows why.
6. `read help` now lists two `studio` webhooks for the routine's host.

## 3. Connect Dots

1. In ChatGPT, add a connector with the MCP server URL `https://<name>.trycloudflare.com/mcp`
   and approve Studio's consent page (**Connect ChatGPT** or the name ChatGPT registers).
2. Use the connector from Dots. Dots subscribes to `thread.updated` and
   `discovery.updated` itself; Studio checks its callback with a signed challenge first.
3. Ask Dots to call `read help`. Expect `client: openai`, two `client` subscriptions and
   "Nothing to set up". If there are none, see Troubleshooting.

## 4. Run real work

From Grok or Dots, ask for work that needs the person, for example:

> Use `create discovery` to start a small delivery thread that appends "Webhook check" to
> the README. Before changing anything, it must ask me to confirm the wording.

Each connected client should then report, in this order:

| Event | What the client shows | What you do |
| --- | --- | --- |
| `discovery.updated progress` (repeated) | Chief is working on the ask | nothing |
| `discovery.updated completed` | Chief started the thread | nothing |
| `thread.updated started` | The thread started | nothing |
| `thread.updated question` | "…asked you a question" and the question | Answer in Grok or Dots. The client makes the `next` call. |
| `thread.updated started` / `progress` | Work continues; progress at most every 30 s | nothing |
| `thread.updated completed` | The thread finished | Open `studioUrl` to review |

Answer once from Grok and once from Dots (on a second thread) to check both clients.
A question asked of a teammate shows as "asked a teammate a question" and has no
answering call.

## 5. Inspect the Studio side

Subscriptions, in the stack's database:

```sh
docker exec -i supabuild-dev-4-postgres sh -c 'psql -U "$POSTGRES_USER" -d supabuild -At' <<'SQL'
SELECT set_config('search_path', (SELECT schemaname FROM pg_tables
  WHERE tablename = 'mcp_event_subscriptions' LIMIT 1), false);
SELECT origin, event, url, auth_header IS NOT NULL AS auth, expires_at
FROM mcp_event_subscriptions ORDER BY origin, url, event;
SQL
```

Expect `studio` rows for Grok (authorization header, no expiry) and `client` rows for
Dots (no header, a 24-hour expiry that Dots refreshes). In the `cargo dev` output,
`event undeliverable after retries` names a receiver that kept failing.

## Pass criteria

- [ ] Grok: OAuth consent completes, `read help` reports `grok`, and the webhook test event reaches the routine.
- [ ] Dots: OAuth consent completes, `read help` reports `openai` with two `client` subscriptions.
- [ ] Both clients receive started, question, progress and completed for the same thread.
- [ ] An answer from each client, made with the event's `next`, resumes the thread.
- [ ] Revoking a connection in Settings → Agents stops its events.

## Troubleshooting

- **No events at all.** Stacks older than this change never ran the events sweep under
  `cargo dev`. Rebuild from current main.
- **Webhook test refused.** The receiver must be public HTTPS and answer 2xx. Routines
  that need a token need the `Authorization` value.
- **Dots shows no subscriptions.** Dots speaks protocol `2026-07-28`: it calls
  `server/discover` (no `initialize`), which must list `2026-07-28` in
  `supportedVersions` and advertise `capabilities.events`, then `events/subscribe`. A
  client that calls `initialize` instead gets the newest connection-era revision,
  `2025-11-25`, by design. If discovery is correct and Dots still does not subscribe,
  record the ChatGPT and Dots versions and report it.
- **The thread says "Not logged in".** The subscription was connected after the
  thread's session started. Answer its question saying the subscription is connected; it
  suspends and wakes its workspace and retries.
- **OAuth fails after a tunnel restart.** The origin changed. Restart the stack with the
  new `SUPABUILD_DEV_PUBLIC_ORIGIN` and reconnect the clients.

## Clean up

Revoke the test connections in **Settings → Agents**, stop `cargo dev` and `cloudflared`
with Ctrl-C, and run `SUPABUILD_DEV_SLOT=4 cargo dev reset` only if you no longer need
the slot's data. Reset removes that slot's sandboxes.
