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
- A Claude Code or Codex subscription for the founder, so threads can change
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
**Settings → Personal → Inference → Claude → Sign in** (on this Mac: the sign-in returns to a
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
   `client: cursor`, no webhooks, `messageDelivery.connection` `none`, and a `suggestion`.
   Grok Bot asks you one yes-or-no question: "Teammates' messages wait until you next use
   this bot. Do you want Supabuild updates in this chat? …", with "Supabuild updates" as the
   routine's name.
4. Answer yes (optionally with another name). Grok Bot creates the routine with a webhook
   trigger. In the next message, without being asked, Grok Bot says the routine exists but is not connected yet and gives you one link that opens the routine where its webhook URL and key are shown.
   Copy both and paste them into the chat. Grok Bot then calls `update webhook?url=<its URL>` with the key as body.
   A bare key, `Bearer <key>`, and `Authorization: Bearer <key>` are stored as the Authorization header.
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
   expect `client: openai`, no webhooks, `messageDelivery.connection` `none`, the step
   "Until message delivery is set up, teammates' messages wait for the next time you use
   this bot." and a `suggestion` that offers to watch teammates' messages, decisions,
   threads and Discovery asks. It says how Dots will tell you: a waiting decision in text
   (title, who proposed it, what it asks, and the Studio link) so you can decide in the
   chat, the card only when you ask.
3. Ask Dots: "Tell me when a teammate messages me, when a decision is waiting for me, and
   when my threads and Discovery asks need me." Dots subscribes to `message.updated`,
   `decision.requested`, `thread.updated` and `discovery.updated` itself. Or say yes to
   its offer: then Dots also subscribes to `setup.updated` for browser setup steps, five
   events in all. Studio checks its callback with a signed challenge first. How Dots
   answers each event comes from these instructions, not from the event: payloads carry
   facts only.
4. Ask Dots to `read help` again. Expect four `client` subscriptions if you asked as in
   step 3, or five (the fifth is `setup.updated`) if you said yes to the offer. Also expect
   `messageDelivery.connection` `receiving`, the step "This client subscribed itself
   (events/subscribe) to …" naming them, and no `suggestion`. A watch without
   `message.updated` keeps `messageDelivery.connection` at `none` and keeps the
   `suggestion`. If there are no subscriptions, see Troubleshooting.

## 4. Run real work

From Grok or Dots, ask for work that needs the person, for example:

> Use `create discovery` to start a small thread that appends "Webhook check" to
> the README. Before changing anything, it must ask me to confirm the wording.

Each connected client should then report, in this order:

| Event | What the client shows | What you do |
| --- | --- | --- |
| `discovery.updated progress` (repeated) | "Chief is still working on your Discovery ask." | nothing |
| `discovery.updated completed` | "Chief answered your Discovery ask." | nothing |
| `thread.updated started` | The thread started | nothing |
| `thread.updated question` | which thread, the question, and the Studio link | Answer in Grok or Dots. The client makes the event's `answerWith` call with your answer. |
| `thread.updated started` / `progress` | Work continues; progress at most every 30 s | nothing |
| `thread.updated completed` | The thread finished, and whether its change is ready to submit for review | Open `studioUrl` to review |
| `thread.updated available` | The change became ready to submit for review after the thread finished | Open the change's link to review and submit it |
| `thread.updated held` | The change conflicts with its base branch, or its approved revision no longer applies | Ask the thread to merge the base branch, or open the change's link |

On project-wide `thread.updated` subscriptions, source-change steps (`submitted`, `approved`, `merged`, `held`) are scoped to members with a stake (thread followers, the change's requester, or its named reviewer), with one first `submitted` notice to project approvers for newly raised changes (excluding own raises). When the connection also subscribes to `thread.activity` and receives the matching change entry, duplicate `thread.updated` `merged` and non-reviewer `submitted` copies are dropped so each event wakes once. Single-thread subscriptions keep every step.

Answer once from Grok and once from Dots (on a second thread) to check both clients.
A question asked of a teammate names the thread and the question, and has no
answering call.

## 5. A decision waiting for you

The founder may decide (Content steward). Proposals that were already waiting when a client
subscribed are not sent; only ones published afterwards are.

1. From Grok or Dots, ask for a new proposal, for example:
   > Use `create knowledge/decisions/webhook-check.md` to propose: "Release notes name the
   > webhook check."
2. Within a few seconds each client reports `decision.requested requested`. The summary
   names the proposal and what it asks, and ends with the Studio link. The payload carries facts only:
   `documentId`, `title`, `proposedBy`, `canDecide`, `studioUrl` and `readWith`, and no
   instruction. Dots tells you in text, as you approved: the title, who proposed it, what it
   asks, and the Studio link, so you can decide in the chat. A Dot can wake without the event's data
   (openai/codex#50714); the event's description names `read knowledge?standing=proposed`,
   which lists what is waiting.
3. Accept it in the chat, with your reason, or in Studio. A card asked for in a dot does not
   render (observed with every app, 2026-11-05); `show_decision` renders the card in a Work chat
   or a Chat. Each client reports `accepted`. Propose another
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

## 7. OpenAI's subscription test scenarios

These are the cases [OpenAI's MCP Events guide](https://developers.openai.com/plugins/build/mcp-events)
asks a server to test. Run them with Dots connected and subscribed (section 3) and a thread
from section 4. The helpers below read the stack's database and send hand-signed events to
Dots' callback, as Studio would:

```sh
sql() {
  docker exec -i supabuild-dev-4-postgres sh -c 'psql -U "$POSTGRES_USER" -d supabuild -At -F" "' <<SQL
\o /dev/null
SELECT set_config('search_path', (SELECT schemaname FROM pg_tables
  WHERE tablename = 'mcp_event_subscriptions' LIMIT 1), false);
\o
$1
SQL
}
read -r SUB URL SECRET <<<"$(sql "SELECT id, url, secret FROM mcp_event_subscriptions
  WHERE origin='client' AND event='thread.updated' LIMIT 1;")"
THREAD=<the thread from section 4>
body() { # body <event id> <progress text>
  printf '{"eventId":"%s","name":"thread.updated","timestamp":"%s","data":{"threadId":"%s","change":"progress","state":"running","progress":"%s","untrusted":["progress"]},"cursor":null}' \
    "$1" "$(date -u +%Y-%m-%dT%H:%M:%S.000Z)" "$THREAD" "$2"
}
send() { # send <event id> <body> [secret]: one POST signed with the subscription's secret
  ts=$(date +%s)
  sig=$(python3 -c 'import base64,hashlib,hmac,sys; s,i,t,b=sys.argv[1:]; k=base64.b64decode(s.removeprefix("whsec_")); print("v1,"+base64.b64encode(hmac.new(k,f"{i}.{t}.{b}".encode(),hashlib.sha256).digest()).decode())' "${3:-$SECRET}" "$1" "$ts" "$2")
  curl -s -o /dev/null -w '%{http_code}\n' "$URL" -H 'content-type: application/json' \
    -H "webhook-id: $1" -H "webhook-timestamp: $ts" -H "webhook-signature: $sig" \
    -H "x-mcp-subscription-id: $SUB" --data-raw "$2"
}
```

1. **Repeated subscription requests.** Note the proofs on record:
   `sql "SELECT url, verified_at FROM mcp_event_verifications;"`. Ask Dots to subscribe to
   the same events again. Expect the same subscription IDs, and `verified_at` unchanged:
   Studio does not challenge a callback again for 24 hours while its secret is the same.
   A subscription with a new secret is challenged, and `verified_at` moves. A subscription
   whose last delivery failed is challenged at every refresh, and a passed challenge clears
   the failure. If the refresh
   replaced the secret, `previous_secret` and `rotated_at` are set on the subscription and
   for the next hour each delivery's `webhook-signature` carries two signatures, new then
   old.
2. **Expiration and refresh across a server restart.** Note `expires_at` and `updated_at`
   of the `client` rows, stop `cargo dev` with Ctrl-C and start the same slot again. Expect
   the rows unchanged and events for the thread still arriving. `refreshBefore` is the
   expiry itself: when Dots refreshes, `expires_at` moves forward by up to 24 hours and
   `updated_at` changes. A row whose `expires_at` passes without a refresh is deleted by
   the next sweep and its events stop; record the Dots version if that happens.
3. **Account disconnection.** Revoke the ChatGPT connection in **Settings → Agents**.
   Within one sweep (5 seconds) expect no `mcp_event_subscriptions` or
   `mcp_event_verifications` rows for that connection, and no further events. Reconnect
   and subscribe again before the next steps.
4. **Revoked access to a subscribed resource.** Ask Dots to watch one thread only. Remove
   the member from the group that gives them the project (**Admin → Groups**), then move
   the thread on (send it a message from Studio). Expect no event for it: each event is
   read again under the connection first, and an unreadable thread is skipped, or the
   connection no longer holds the project and its subscriptions are removed. A proposal
   the connection can no longer read reports `withdrawn` with no title. Restore the
   membership afterwards.
5. **Invalid signatures.** `send evt_runbook_forged "$(body evt_runbook_forged 'Forged')" "whsec_$(head -c 32 /dev/urandom | base64)"`.
   Expect a 4xx and nothing in Dots. Then change one byte of a correctly signed body:
   the same result.
6. **Duplicate deliveries.** Send one event twice with the same ID, as Studio's retries do:
   `B=$(body evt_runbook_duplicate 'Duplicate check'); send evt_runbook_duplicate "$B"; send evt_runbook_duplicate "$B"`.
   Expect 2xx both times and Dots reporting "Duplicate check" once.
7. **Bursts, with batching enabled and disabled.** In the Dots task's settings, turn
   batching on. Ask for three proposals in one request (as in section 5), so three
   `decision.requested requested` events leave in one sweep, each as its own POST. Expect
   one run that reports all three. Turn batching off and repeat with three new proposals:
   expect one run per proposal. The hand-signed equivalent is three `send` calls with
   different event IDs.
8. **Feedback loops.** Let Dots answer a thread's question (section 4). Its answer resumes
   the thread, which sends `thread.updated started` and then progress. Expect Dots to report
   these without acting on them: no second answer, no new message to the thread.
   `sql "SELECT count(*) FROM team_questions WHERE thread_id='$THREAD' AND answer IS NOT NULL;"`
   stays at the number of questions asked. Likewise, accepting a proposal from Dots sends
   `accepted`, and Dots must not accept or reject anything in reply.
9. **Wake without the event's data (openai/codex#50714).** When a Dot run shows no `data`, expect it to read `knowledge?standing=proposed` (or `threads`) and report what is waiting.

## Pass criteria

- [ ] Grok Bot: OAuth consent completes, Grok Bot offers Supabuild updates, and after one yes the routine exists, receives the `webhook.test` event, and shows in Settings → Agents.
- [ ] Dots: OAuth consent completes, `read /` and `read help` offer to watch Supabuild while `messageDelivery.connection` is `none`, and after a yes to the offer it reports `openai` with five `client` subscriptions (`message.updated`, `decision.requested`, `thread.updated`, `discovery.updated` and `setup.updated`), `messageDelivery.connection` `receiving` and no `suggestion`.
- [ ] Both clients receive started, question, progress and completed for the same thread.
- [ ] An answer from each client, made with the event's `answerWith`, resumes the thread.
- [ ] Dots announces a waiting decision in text (title, proposer, link) and opens the card only when asked.
- [ ] Both clients receive `decision.requested` requested, then accepted (and, for a second proposal, rejected); an Editor's connection receives none.
- [ ] Revoking a connection in Settings → Agents stops its events.
- [ ] OpenAI's scenarios in section 7 behave as described: no repeat challenge, refresh after a restart, nothing after disconnection or lost access, forged events refused, duplicates and bursts shown once per run as batching sets, and no feedback loop.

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
