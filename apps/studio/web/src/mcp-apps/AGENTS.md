# MCP Apps cards

Follow the [Studio notes](../../../AGENTS.md) first. These notes cover the MCP Apps view (`View.tsx`, `bridge.ts`,
`cards/`), its copy and shaping (`../mcp-apps-cards.mjs`), and the index page that shows them
(`../McpAppsIndex.tsx`, `../mcp-apps-index.mjs`). Server paths below are relative to
`apps/studio/server/src/system_mcp/`, or to `apps/studio/server/src/` for `team_work.rs`, `integrations/` and
`source/`.

## What the work is

Treat the product as user journeys across hosts: a person, their assistant and Studio's agents moving one idea from
capture to a merged change. A task here is usually "update this flow". Judge it by whether each key step is obvious
and valuable where the person meets it, in their host, at that moment. Prefer small, real, key screens shown in
context over new surfaces, and keep one step per screen.

The journey's steps and channels are in `JOURNEY` in [`../mcp-apps-index.mjs`](../mcp-apps-index.mjs). Read it before
changing a step; it says what each channel gets at each step and which gaps are known.

## What each host actually gets

Which host a connection is comes from its OAuth client (`studio-identity` `agent_access/registration.rs`
`classify`): its redirects first (a host's own HTTPS callback pins it, `HOST_REDIRECTS`; a loopback callback never
pins), then its configured provider, then its registered name (`registered_kind`).

- **ChatGPT and Claude: the card.** Kinds in `CARD_KINDS` (`mcp_apps.rs`) get the six card tools and the view
  whether pinned or not, and pinning decides the rest: only a pinned host is `routed` (its model gets the routing
  instructions) and `decides` (its card may carry the person's own actions). The card renders in our iframe. The
  host draws its own chrome around it and passes its theme, style variables and fonts in `hostContext`, which
  `applyHostContext` in [`bridge.ts`](bridge.ts) maps onto Studio's tokens (`HOST_TOKENS`). Host fonts are observed
  not to reproduce outside the host, so a card only looks final inside a real host. Only the widget domain
  (`ui.domain`, `openai/widgetDomain`) is ChatGPT's alone (`mcp_apps.rs` `view_meta`, `chatgpt`).
- **dots (OpenAI's always-on agents in ChatGPT, including Work chat): MCP Events as text, a card when offered.**
  Studio delivers `discovery.updated`, `thread.updated` and `decision.requested` by webhook (`events/mod.rs`
  `definitions`), each with one plain-language summary Studio writes (`events/observe.rs` `describe`). When a
  person must decide, or is being told an outcome, that summary names the work and quotes the question, proposal
  or change, then the Studio link. On a
  connection with cards, a thread that delivered or whose change moved also names its card call (`showWith`,
  `events/observe.rs` `with_card`), and a decision's card opens only when the person asks (`events/settings.rs`
  `WATCH_INSTRUCTIONS`). An event itself carries no images.
- **Grok Bot and Codex: tool text.** The model reads the tool result (JSON text, plus a plain next-step line for a
  thread, `server.rs` `with_walkthrough`) and writes its own reply. Codex registers by name and is never pinned
  (`registered_kind`); Grok Bot registers as Cursor, and over a loopback callback it is unpinned too. Unpinned hosts
  get no card actions (`decides`). Grok Bot also hears MCP Events
  ([`docs/agent-integrations.md`](../../../docs/agent-integrations.md), Qualification).

## Decisions, and why

- **Images go to the card as widget-only data, never as a URL to the model.** A delivered thread's walkthrough
  reaches the card as JPEG `data:` URLs in widget-only `_meta` (`mcp_apps.rs` `WALKTHROUGH_META`, filled in
  `server.rs` `with_walkthrough`). The model gets the same images as inline image blocks after their captions,
  within claude.ai's tool result limit ([`docs/agent-integrations.md`](../../../docs/agent-integrations.md)). Why no
  URLs: ChatGPT is observed to auto-load only URLs in OpenAI's public index, so a private one shows as an unverified
  image, and a signed or public link leaks to anyone a chat is shared with. So reads carry no screenshot path
  (`links.rs` `annotate`) and thread events carry no screenshots (`events/observe.rs` `thread_payload`, test
  `a_delivered_thread_payload_links_its_pull_request_and_preview_never_its_images`).
- **A person's actions are card-only.** `decide_proposal` and the change actions (`ChangeAction`: submit, approve,
  ask for changes) are app-only tools (`"visibility": ["app"]`), listed only where `decides` holds. Studio can't see
  who clicked, so each also spends a one-time approval that `show_thread` mints and hands only to the card in
  widget-only `_meta`: submit and approve for the change's open step only, bound to the person, change and head; ask
  for changes for a completed thread (`mcp_apps/approvals.rs` `for_card`, `APPROVAL_META`). The card draws Submit or
  Approve only while it holds that step's approval (`../mcp-apps-cards.mjs` `changeAct`), so a failed mint or a host
  that drops `_meta` shows the change's Studio page, never a button Studio refuses. Never give the model a path
  to these.
- **One card anatomy, at most two actions, one vocabulary.** `Actions` in [`cards/shared.tsx`](cards/shared.tsx)
  shows two by default (`max = 2`), primary first; Capture's question options allow three (`MAX_OPTION_BUTTONS`),
  a known exception. All card copy comes from `CARD_WORDS` and `THREAD_WORDS` in
  [`../mcp-apps-cards.mjs`](../mcp-apps-cards.mjs); reuse a word there before adding one.
- **The index shows our bare card and never imitates host chrome.** Host chrome (titles, expand, the fullscreen
  frame) and fonts are drawn by ChatGPT and Claude, differ per host and change without us, so the index sends the
  view no host styling and draws no frame (`../McpAppCard.tsx`). The real host look is checked in the hosts.
- **The index is no host check.** It runs the view same-origin in Studio, not in a host's sandbox under the
  resource's CSP, so it can't catch a CSP or sandbox problem; the card harness and the live hosts do.

## Known gaps

Each is real today; say so in the journey rather than hiding it.

- **Notified when released:** no release event exists. `OFFERS` in `events/mod.rs` covers discovery, threads and
  decisions only.
- **Text agents can't submit or approve:** the change actions are app-only and listed only for pinned card hosts
  (test `mcp_apps::tests::mcp_apps_surface_is_gated`).
- **Revising after delivery needs a new thread:** a follow-up to a completed thread is refused for the delivery
  agent (`team_work.rs` `queue_follow_up`); Ask for changes after delivery reaches Chief instead
  (`server.rs` `change_now`, `ChangeRequest::Ask` sends a member message, `integrations/delivery.rs` routes it). Chief
  may still refuse to start the follow-up: delegation is refused (409) while the member has several active
  connected clients in the project (`team_work.rs` `delegate_in`), so the card says only "Chief has your request."
  (`../mcp-apps-cards.mjs` `THREAD_WORDS.asked`).
- **A pull request merged on github.com isn't announced:** only Studio's own approve marks the threads that link it
  as changed (`source/changes.rs`, `team_work.rs` `touch_linking`); the events sweep reads only threads and Our Git
  submissions that moved (`events/store.rs` `changed_threads`).
- **Approve hidden until GitHub checks are readable:** an unreadable check read clears `can_approve` and adds a
  blocker (`source/changes/github.rs`, "GitHub checks could not be verified"), and the card shows the blocker
  instead of Approve (`../mcp-apps-cards.mjs` `changeStep`, the `pending` case).
- **A change that moves while unreadable is announced late:** the thread keeps the last change it read, so the
  move is news only once it can be read again (test `observe::tests::an_unreadable_change_keeps_the_last_one`).
- **dots get no images:** an event is text only, so a delivered walkthrough is seen only by opening the card. No
  event fires before a change is submitted (test `observe::tests::a_thread_change_is_news_once_submitted`).

## Keeping the journey true

The journey (`../mcp-apps-index.mjs` JOURNEY) is the per-step source of truth; a behaviour change updates it in the same change.
`apps/studio/scripts/check.sh` fails when it drifts: card fixtures must carry the required fields of the server's card output schemas (`mcp_apps::tests::index_fixtures_fit_their_card_schemas`), dots text is generated from the real event summaries into `event-summaries.json` (`observe::tests::journey_event_summaries_match_the_web_copy`; regenerate with `STUDIO_WRITE_JOURNEY=1 cargo test --manifest-path apps/studio/server/Cargo.toml journey_event_summaries`), and each gap cell names the server test that proves it, which the web tests check exists.

Link to the journey data from docs and reviews; never copy its cell text, which goes stale.

## Writing here

- Card copy follows Studio's typography rule: `…` and `’` in user-facing strings.
- Card result shapes are additive within a view version; bump `web/chatgpt-view-version` for any breaking change
  to the shell, CSP, the `_meta` the view reads, or the bridge protocol (`mcp_apps.rs` `VIEW_VERSION`).
- The six card tools reach nothing the path tools don't: each is one path call under the connection's own grant
  (`mcp_apps.rs` module docs). The person-only actions (`decide_proposal`, `ChangeAction`) have no path tool and
  are gated by `decides`.
- Tool copy says what each tool returns or does, then "Use this when…", in positive words; a sibling is named as
  the route for its case ("to look something up, use search or read"). Card
  descriptions end by saying card hosts show a card, since unpinned card hosts read the same text. Listed titles are
  short actions; a card's own `title` is the journey's noun, and `open_decisions` keeps its organization title for
  the sidebar. Every card route fits in ROUTING's first 219 characters (`mcp_apps::tests` `PREVIEW_CHARS`). The
  server instructions carry only what no description can. Rerun the golden prompts
  ([`docs/agent-integrations.md`](../../../docs/agent-integrations.md), Golden prompts) after each change.
