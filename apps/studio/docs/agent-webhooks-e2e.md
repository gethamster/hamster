# Agent webhooks: local end-to-end test

This runbook checks that Grok Bot and ChatGPT Dots hear about System work through MCP
Events, against a local `cargo dev` stack: questions that need the person, progress while
work runs, completion, and proposals waiting for the person to decide. Grok receives
events through a webhook set in Studio settings (a Grok routine). Dots subscribes itself
(`events/subscribe`) when you ask it to watch something. Both get the same events and
payloads. See [MCP Events](agent-workflow-protocol.md#mcp-events) for the contract.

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

A slot keeps the origin it was first started with. A quick tunnel's name changes every
time it starts, so keep `cloudflared` running for the whole test. If it stops, start a
fresh slot with the new origin (the old slot's identity service refuses a different
one), connect the Claude subscription again and reconnect both clients.

## 2. Connect Grok Bot

Grok Bot runs on Cursor's agent platform: it registers with Studio as **Cursor**, and its
routines are Cursor automations whose webhook URLs look like
`https://api2.cursor.sh/automations/webhook/<id>` and expect an `Authorization` header.

1. In Grok Bot, add a custom remote MCP server: `https://<name>.trycloudflare.com/mcp`.
2. It registers itself and opens Studio's consent page: **Connect Cursor**, marked
   *Unverified agent*, returning to `cursor.com`. Choose the project and select
   **Connect agent**.
3. Ask Grok Bot anything, or "read help". Grok Bot reads `help` at the start: expect
   `client: cursor`, no webhooks, and a `suggestion`. Grok Bot asks you one yes-or-no
   question: "Do you want Supabuild updates in this chat? …", with "Supabuild updates" as the
   routine's name.
4. Answer yes (optionally with another name). Grok Bot creates the routine with a webhook
   trigger. Grok Bot's platform shows the routine's URL and key only to you (as links), so
   open them and paste both into the chat. Grok Bot then calls `update webhook?url=<its URL>` with its `Authorization` value as body.
   Studio sends a signed `webhook.test` event, which the routine must accept; Grok Bot then
   tells you the host (`api2.cursor.sh`).
5. Check the Studio side: **Settings → Agents → Cursor → Webhook** shows the same webhook,
   and `read webhook` returns it. `read help` now lists three `studio` webhooks
   (`thread.updated`, `discovery.updated`, `decision.requested`) and no `suggestion`.

To set it by hand instead: create the automation yourself, then give Grok Bot its URL and
key, or paste them in **Settings → Agents → Cursor → Webhook** and select **Test and save**.

## 3. Connect Dots

1. In ChatGPT, add a connector with the MCP server URL `https://<name>.trycloudflare.com/mcp`
   and approve Studio's consent page (**Connect ChatGPT** or the name ChatGPT registers).
2. Use the connector from Dots and ask it to `read help`. Before it subscribes to anything,
   expect `client: openai`, no webhooks, the step "Until then this connection hears no
   events." and a `suggestion` that offers to watch decisions, threads and Discovery asks
   and says how Dots will tell you: a waiting decision in text (title, who proposed it,
   Studio link) with an offer to open it, the card only when you ask.
3. Ask Dots: "Tell me when a decision is waiting for me, and when my threads and Discovery
   asks need me." (or say yes to its offer). Dots subscribes to `decision.requested`,
   `thread.updated` and `discovery.updated` itself; Studio checks its callback with a
   signed challenge first. How Dots answers each event comes from these instructions, not
   from the event: payloads carry facts only.
4. Ask Dots to `read help` again. Expect three `client` subscriptions, "Nothing to set up:
   this client subscribed itself" naming them, and no `suggestion`. If there are none, see
   Troubleshooting.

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
| `thread.updated question` | "…asked you a question" and the question | Answer in Grok or Dots. The client makes the event's `answerWith` call with your answer. |
| `thread.updated started` / `progress` | Work continues; progress at most every 30 s | nothing |
| `thread.updated completed` | The thread finished | Open `studioUrl` to review |

Answer once from Grok and once from Dots (on a second thread) to check both clients.
A question asked of a teammate shows as "asked a teammate a question" and has no
answering call.

## 5. A decision waiting for you

The founder may decide (Content steward). Proposals that were already waiting when a client
subscribed are not sent; only ones published afterwards are.

1. From Grok or Dots, ask for a new proposal, for example:
   > Use `create knowledge/decisions/webhook-check.md` to propose: "Release notes name the
   > webhook check."
2. Within a few seconds each client reports `decision.requested requested`: "A proposal
   is waiting for you to accept or reject it." The payload carries facts only:
   `documentId`, `title`, `proposedBy`, `canDecide`, `studioUrl` and `readWith`, and no
   instruction. Dots tells you in text, as you approved: the title, who proposed it and the
   Studio link, and offers to open it. It calls `show_decision` (the card) only when you
   ask it to open the proposal. A Dot can wake without the event's data
   (openai/codex#50714); the event's description names `read knowledge?standing=proposed`,
   which lists what is waiting.
3. Ask Dots to open it, then accept it on the card (or in Studio). Each client reports `accepted`. Propose another
   and reject it: `rejected`. A proposal that leaves the knowledge graph, or that the
   connection can no longer read, is reported as `withdrawn` with no title.
4. A member who may not decide (an invited Editor) hears none of these.

## 6. Inspect the Studio side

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

- [ ] Grok Bot: OAuth consent completes, Grok Bot offers Supabuild updates, and after one yes the routine exists, receives the `webhook.test` event, and shows in Settings → Agents.
- [ ] Dots: OAuth consent completes, `read help` says it hears no events until asked, and after you ask it reports `openai` with three `client` subscriptions.
- [ ] Both clients receive started, question, progress and completed for the same thread.
- [ ] An answer from each client, made with the event's `answerWith`, resumes the thread.
- [ ] Dots announces a waiting decision in text (title, proposer, link) and opens the card only when asked.
- [ ] Both clients receive `decision.requested` requested, then accepted (and, for a second proposal, rejected); an Editor's connection receives none.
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
- **"studio_origin differs from the persisted installation" on start.** The tunnel's
  name changed and the slot keeps its first origin. Start a fresh slot
  (`SUPABUILD_DEV_SLOT=<free N>`) with the new `SUPABUILD_DEV_PUBLIC_ORIGIN`, or use a
  named tunnel with a stable hostname.

## Clean up

Revoke the test connections in **Settings → Agents**, stop `cargo dev` and `cloudflared`
with Ctrl-C, and run `SUPABUILD_DEV_SLOT=4 cargo dev reset` only if you no longer need
the slot's data. Reset removes that slot's sandboxes.
