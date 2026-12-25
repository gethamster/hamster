# MCP Apps cards

Follow the [Studio notes](../../../AGENTS.md) first. These notes cover the MCP Apps view (`View.tsx`, `bridge.ts`,
`cards/`), its copy and shaping (`../mcp-apps-cards.mjs`, and the thread page's timeline in `../thread-card-timeline.mjs`), and the index page that shows them
(`../McpAppsIndex.tsx`, `../McpAppsIndexWeb.tsx`, `../mcp-apps-index.mjs`, `../flows`). Server paths below are relative to
`apps/studio/server/src/system_mcp/`, or to `apps/studio/server/src/` for `team_work.rs`, `integrations/` and
`source/`.

## What the work is

Treat the product as user journeys across hosts: a person, their assistant and Studio's agents moving one idea from
capture to a merged change. A task here is usually "update this flow". Judge it by whether each key step is obvious
and valuable where the person meets it, in their host, at that moment. Prefer small, real, key screens shown in
context over new surfaces, and keep one step per screen.

The user journeys are Given/When/Then scenarios, each with a falsifier, stored as JSON in [`../flows`](../flows/README.md),
one file per flow; they are not Gherkin files and nothing parses or runs them. Each step of ours carries the platform it
is cast on, its screens from the code (a real card, a Studio web screen, our own page drawn from its source, or what
must be true), its Given / When / Then and falsifier, and any friction; under `observed` sits what each platform
recorded. The page renders each flow as an artboard, with scenario details on each step. Read the flow before
changing a step.

## What each host actually gets

Which host a connection is comes from its OAuth client (`studio-identity` `agent_access/registration.rs`
`classify`): its redirects first (a host's own HTTPS callback pins it, `HOST_REDIRECTS`; a loopback callback never
pins), then its configured provider, then its registered name (`registered_kind`).

- **ChatGPT and Claude: the card.** Kinds in `CARD_KINDS` (`mcp_apps.rs`) get the eight card tools and the view
  whether pinned or not, and pinning decides the rest: only a pinned host is `routed` (its model gets the routing
  instructions) and `decides` (its card may carry the person's own actions). The card renders in our iframe. The
  host draws its own chrome around it and passes its theme, style variables and fonts in `hostContext`, which
  `applyHostContext` in [`bridge.ts`](bridge.ts) maps onto Studio's tokens (`HOST_TOKENS`). Host fonts are observed
  not to reproduce outside the host, so a card only looks final inside a real host. Only the widget domain
  (`ui.domain`, `openai/widgetDomain`) is ChatGPT's alone (`mcp_apps.rs` `view_meta`, `chatgpt`).
- **dots and Work chat (where ChatGPT hears MCP Events): MCP Events as text.**
  Studio delivers `discovery.updated`, `thread.updated` and `decision.requested` by webhook (`events/mod.rs`
  `definitions`), each with one plain-language summary Studio writes (`events/observe.rs` `describe`). Events a
  webhook gets within a few seconds arrive as one `events.batch` call with a combined summary (`events/batch.rs`). When a
  person must decide, or is being told an outcome, that summary names the work and quotes the question, proposal
  or change, then the Studio link. A decision's card opens when the person asks (`events/settings.rs`
  `WATCH_INSTRUCTIONS`): it renders in a Work chat or a Chat; a card asked for in a dot was observed not to render,
  with every app. An event itself carries no images.
- **Grok Bot and Codex: the card tools and the view, unpinned.** Both are in `CARD_KINDS`, so they get the eight
  card tools and the view like any card host; whether a card is drawn is the host's call. Codex registers by name and
  is never pinned (`registered_kind`); Grok Bot registers as Cursor, and over a loopback callback it is unpinned too.
  Unpinned hosts get no routing paragraph and no card actions (`decides`). Grok Bot's desktop app has an MCP Apps
  host behind its own feature gate, and its backend decides per chat whether a connector's view is shown; when it
  is not, the model reads the tool result (JSON text, plus a plain next-step line for a thread, `server.rs`
  `with_walkthrough`) and writes its own reply. Its frames are inline only (`availableDisplayModes: ["inline"]`), so a
  list's Show all expands in place (`cards/shared.tsx` `useShowAll`), and the card fills the frame, so right-aligned
  pills and names sit at the host's own edge; they grow to the reported height, and carry a `window.openai` shim for Apps SDK
  views (with `setWidgetState` and `sendFollowUpMessage`), so the view tells ChatGPT by its `requestModal`, which the
  shim lacks, or `setOpenInAppUrl` (`../mcp-apps-cards.mjs` `isChatGPTHost`), never by `window.openai` alone.
  A write the view makes needs a recent click in the card, and a read is documented to run without one
  ([Grok Bot's MCP page](https://docs.grok.com/grok-bot/mcp), MCP Apps); the fullscreen decisions page's own
  `show_thread` read was observed refused there while it still drew that page inline. It no longer does
  (`isFullLayout`), and the page keeps its Threads section on every host, showing a refusal as an error.
  Grok Bot also hears MCP Events ([`docs/agent-integrations.md`](../../../docs/agent-integrations.md), Qualification).

## Decisions, and why

- **Images go to the card as widget-only data; the model gets image blocks and member links.** A thread's media
  reach the card as JPEG `data:` URLs in widget-only `_meta` (`mcp_apps.rs` `MEDIA_META`, filled in
  `media_reads.rs` `with_images`), each with its preview's member-scoped link (`preview`). Those `data:` URLs share the
  model's budget, so with several items each is small; the card draws one first, then the preview from its link once it
  loads, at the same size (`pictureSource`), and keeps the `data:` URL where the link doesn't load. A video plays in the
  card from its member-scoped link. Both links are on Studio's origin, which the view's resource domains allow
  (`view_meta`). The model gets the same previews as image blocks after their captions,
  within claude.ai's tool result limit ([`docs/agent-integrations.md`](../../../docs/agent-integrations.md)), and since
  decision 622a0587 (section 5.4) the read's `media` list carries a member-scoped `url` and `previewUrl` for each item:
  a link acts only as the reading member, lasts at most 24 hours and stops when their access ends. ChatGPT is observed
  to auto-load only URLs in OpenAI's public index, so a private one shows as an unverified image: the ontology tells the
  model to show the card where offered, otherwise give the link, and never write it as an inline image on ChatGPT.
  Thread events still carry no images (`events/observe.rs` `thread_payload`, test
  `a_delivered_thread_payload_links_its_pull_request_and_preview_never_its_images`).
- **A person's actions are card-only.** `decide_proposal` and the change actions (`ChangeAction`: submit, approve,
  ask for changes, which no card calls now) are app-only tools (`"visibility": ["app"]`), listed only where `decides` holds. Studio can't see
  who clicked, so each also spends a one-time approval that `show_thread` mints and hands only to the card in
  widget-only `_meta`: submit and approve for the change's open step only, bound to the person, change and head; ask
  for changes for a completed thread, which the card no longer uses (`mcp_apps/approvals.rs` `for_card`,
  `APPROVAL_META`). The card draws Submit or
  Approve only while it holds that step's approval (`../mcp-apps-cards.mjs` `changeAct`), so a failed mint or a host
  that drops `_meta` shows the change's Studio page, never a button Studio refuses. Never give the model a path
  to these.
- **One card anatomy, at most two actions, one vocabulary.** `Actions` in [`cards/shared.tsx`](cards/shared.tsx)
  shows two by default (`max = 2`), primary first; Capture's question options allow three (`MAX_OPTION_BUTTONS`),
  a known exception. All card copy comes from `CARD_WORDS` and `THREAD_WORDS` in
  [`../mcp-apps-cards.mjs`](../mcp-apps-cards.mjs); reuse a word there before adding one.
- **Journey frames show the conversation in its agent.** The journey canvas surrounds captured text and the
  real card with a reference agent frame. It uses the supplied visual references for conversation layout, while
  the card itself keeps its own view bundle (`../McpAppCard.tsx`). Actual host chrome, fonts, and sandbox behavior
  remain part of live-host verification. The real host look is checked in the hosts.
- **The index is no host check.** It runs the view same-origin in Studio, not in a host's sandbox under the
  resource's CSP, so it can't catch a CSP or sandbox problem; the card harness and the live hosts do.

## House rules

Every card follows these. `#dev/components` shows every card state and the real pills and buttons.

- Match Studio; never invent a new look. Hosts supply only color and font.
- Host chrome and fonts come from ChatGPT and Claude.
- The status pill sits beside the title, on its first line.
- Pills and affordances carry the information, not prose.
- Expand is a small icon button at the top right, on the title's first line, never in the button row.
- Cards hold no text fields: the host's own message box is the only place to type.
- At most two actions inline, primary first; Capture's question options allow three (see Decisions).
- One filled primary; any other action is outline.
- Buttons are pills; chips and tags are not.
- One relation chip inline; the rest fold into +N.
- The person is a byline at the end of the action row, not a chip.
- Inline holds four or five data points in three blocks, with no nested scroll and no drill-in; more is fullscreen,
  or in place where the host has no fullscreen (`useShowAll`).
- One block gap (`--space-3`) between stacked blocks and `--space-4` card padding.
- The title follows the host's type; two weights inline; no underline at rest.
- One text scale on tokens and a 4px grid, no raw px for type or spacing, text at least 12px.
- Sentence case, plain words, one vocabulary (`CARD_WORDS`, `THREAD_WORDS`).
- Images live in the card as widget-only data, sharpened from their member preview link when it loads; a video plays
  from its member link.
- The thread card's full page is Studio's thread page drawn from the `show_thread` read with Studio's own timeline
  components and models (`thread-card-timeline.mjs`, `cards/ThreadTimeline.tsx`): no work panel, no composer, and its
  one Open in Hamster in the heading.
- No fake affordances, empty containers or helper text that repeats the heading.
- Targets at least 24px for a pointer and 44px on touch.

## Known gaps

Each is real today; say so on the flow screen it affects rather than hiding it.

- **Notified when released:** a merged change's `published` and `deployed` entries reach the thread's followers as
  `thread.activity` (the release watch in `telemetry/signal_releases/watch.rs`); `thread.updated` still ends at
  merged.
- **Text agents can't submit or approve:** the change actions are app-only and listed only for pinned card hosts
  (test `mcp_apps::tests::mcp_apps_surface_is_gated`).
- **Revising after delivery needs Hamster:** a follow-up to a completed thread is refused for the delivery agent
  (`team_work.rs` `queue_follow_up`, and `message threads/<id>` answers `conflict`), and Ask for changes, which reaches
  Chief, is app-only (`ask_for_changes`) and has no field in the card, so the host's agent can't send it. The card's
  route is Open in Hamster.
- **A pull request merged on github.com isn't announced:** only Studio's own approve marks the threads that link it
  as changed (`source/changes.rs`, `team_work.rs` `touch_linking`); the events sweep reads only threads and Our Git
  submissions that moved (`events/store.rs` `changed_threads`).
- **Approve hidden until GitHub checks are readable:** an unreadable check read clears `can_approve` and adds a
  blocker (`source/changes/github.rs`, "GitHub checks could not be verified"), and the card shows the blocker
  instead of Approve (`../mcp-apps-cards.mjs` `changeStep`, the `pending` case). A failed or running check does the
  same: `checksWait` (`source/changes/checks_wait.rs`) names it, and the card's pill shows its label.
- **A change that moves while unreadable is announced late:** the thread keeps the last change it read, so the
  move is news only once it can be read again (test `observe::tests::an_unreadable_change_keeps_the_last_one`).
- **dots get no images:** an event is text only, so a thread's media is seen on the thread's card in a Work
  chat or a Chat, or in Studio. No event fires before a change is submitted (test
  `observe::tests::a_thread_change_is_news_once_submitted`).

## Keeping the flows true

The flow files (`../flows`) are the per-step source of truth; a behaviour change updates them in the same change. Each step's Given/When/Then and falsifier say what must become true; read them before changing what the step covers. Swap a wireframe or missing screen for the real one once it exists.
`apps/studio/scripts/check.sh` fails when they drift: card fixtures must carry the required fields of the server's card output schemas (`mcp_apps::tests::index_fixtures_fit_their_card_schemas`), and the web tests check every flow file's shape, its cards and the copy put over them, its web screens, and each scenario's one When and one falsifier. After a page change, run `npm --prefix apps/studio/web run test:dev-components`.

Link to the flow files from docs and reviews; never copy their text, which goes stale.

## Writing here

- Card copy follows Studio's typography rule: `…` and `’` in user-facing strings.
- Card result shapes are additive within a view version; bump `web/chatgpt-view-version` for any breaking change
  to the shell, CSP, the `_meta` the view reads, or the bridge protocol (`mcp_apps.rs` `VIEW_VERSION`).
- A card acts in the connection's home project unless its call names another with `project` (`mcp_apps.rs`
  `PROJECT_ARGUMENT`). The result then carries the project, and `bridge.callTool` sends it back on every follow-up
  call (`../mcp-apps-cards.mjs` `cardProject`, `inProject`): a card never needs to pass it itself.
- The eight card tools reach nothing the path tools don't: each is one path call under the connection's own grant
  (`mcp_apps.rs` module docs). They are drift to fold into paths: a new capability is a path route, never a card tool
  ([system-mcp-routes](../../../../../.agents/skills/system-mcp-routes/SKILL.md)). The person-only actions (`decide_proposal`, `ChangeAction`) have no path tool and
  are gated by `decides`.
- Tool copy says what each tool returns or does, then "Use this when…", in positive words; a sibling is named as
  the route for its case ("to look something up, use search or read"). Card
  descriptions end by saying card hosts show a card, since unpinned card hosts read the same text; `find_decisions`,
  `show_message` and `capture` draw none (`Card::draws`), so their descriptions say to answer in words: open a match
  with `show_decision`, answer a message with `update messages/<messageId>` (no body acknowledges it), and report a
  capture as saved, still saving, or Chief's question, answered with `update discovery/<invocationId>/requests/<requestId>`.
  A retired card's view code stays while hosts can hold the old tool list: ChatGPT and Claude keep a connector's
  tools until someone refreshes them, so `find_decisions`, `show_message` and `capture` keep their `TOOL_KINDS` entries
  and still draw a list, a message card and a capture card there. Remove such an entry with the next bump of `web/chatgpt-view-version`: the
  server then serves only the new view, which no cached tool list names.
  Listed titles are short actions; a card's own `title` is its tool's noun (`Card::title` in `mcp_apps.rs`), and `open_decisions` keeps its
  organization title for the sidebar. Every card route fits in ROUTING's first 219 characters (`mcp_apps::tests`
  `PREVIEW_CHARS`). The server instructions carry only what no description can. Rerun the golden prompts
  ([`docs/agent-integrations.md`](../../../docs/agent-integrations.md), Golden prompts) after each change.
