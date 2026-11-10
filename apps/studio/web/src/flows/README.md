# Flows

The user journeys `#dev/components` shows, one JSON file per flow, named `<order>-<id>.json`. `bots.json` is the list of platforms each bot is used on (`platforms`: `{ id, label, bot }`, ChatGPT three times, as a normal chat, Work and dots, and Claude twice, as Claude and Claude Duet) and the capability table, one row per platform under the same name. The page reads every file here, so adding or editing a flow needs no code.

Each flow is a Gherkin (BDD) journey, stored as JSON fields: a Feature (the flow's `title`, with its `story` as the description), then Given-When-Then scenarios. A scenario is `{ given, when, then, falsifier }`: the starting state, the one action, the observable outcome, and what would prove it false, which the copied `.feature` carries as a `# Falsifier:` comment. The page renders each flow as an artboard and exposes its scenarios in step details. Tooling can serialize it as a `.feature` with `gherkin` in `../mcp-apps-index.mjs`; `npm test` checks that each copies as valid Gherkin.

A flow is `{ id, title, story, done, steps }`:

- `title` names the real bot when the flow happens in one.
- `story` is one line: who does what, and where.
- `done` is the scenario the whole flow must make true, named "The whole journey". The canvas shows it to the left of the flow's steps, with each step's scenario below its own screens; the step-through pins its Then as "The whole journey ends when".

A step is `{ title, who, bot?, screens, given, when, then, falsifier, friction?, run?, captures?, evals? }`:

- `bot` is `Grok Bot`, `Claude`, `Claude Duet` or `ChatGPT`. Leave it out when the person is in a browser.
- `who` names the person taking the step; their chat turns carry it as their accessible name.
- `screens` holds what the step shows, in order, as one or two frames: a conversation in the bot, its chat turns and the cards it returned as they came, or a page in a browser. A screen is one of:
  - `{ "card": "surface/state", "data": { "dotted.path": value } }`, a real MCP card from `SURFACES` in `../mcp-apps-index.mjs`, with `data` put over its fixture;
  - `{ "web": "key", "data": {...} }`, a real Studio component from `WEB_SCREENS` in `../McpAppsIndexWeb.tsx`;
  - `{ "chat": [{ "from": "person" | "bot", "text": "..." }] }`, a bot's turns;
  - `{ "wireframe": { "page", "by", "source"?, "title", "pill"?, "elements": [], "actions": [] } }`, a page another app or vendor draws, with `by` and, for ours, `source` (the `oss-dashboard/` or `oss-website/` file it is drawn from); a Studio page is a `web` screen;
  - `{ "missing": "The one sentence that must be true." }`.
- `given`, `when`, `then` and `falsifier` are the step's one scenario, one line each.
- `friction` is one sentence naming a real gap in the journey and its fix. Leave it out otherwise. It is our note on the journey, shown under the scenario and never in the copied Gherkin.
- `run` says which live run the step's own screens are: `{ on?, model?, ranBy, blocked?, note? }`. `on` is the platform `id` from `bots.json` (left out in a browser), `model` the model label the platform showed when the capture shows one, `ranBy` who ran it (the persona's own account, or the instance owner standing in), `blocked` what stopped the run when it stopped short, and `note` one clause on what else sets the run apart (no notice arrived, so the ask was adapted). Leave `run` out when the screens come from the code.
- `captures` holds the step as run live on each other platform, keyed by platform `id`: `{ screens, model?, ranBy, blocked?, note?, notComparable? }`, by the same rules. A run that answered something other than this step (another workspace) has no screens and says why in `notComparable`. Only a step a bot acts in has captures.

Each step says where its screen comes from: seen live (where, and by whom), run live and blocked, or from the code. Each flow shows its step count, how many steps were seen live, the first blocked step, and who acts in it where. The page's platform switch shows the flows as cast, or each step a bot acts in as run on one platform: its run, or a note that it hasn't been run there. Steps in a browser or Studio stay as cast. A flow whose people use more than one bot says so beside its title. The copied Gherkin is always the flow as cast.

A step that has been run live shows what the run observed, verbatim: the bot's words, the card or page text, and its Given, When and Then. A step not yet run live is derived from the code, and a live run replaces it once it reaches that step. `bots.json` records what each host did in the latest live run.

`npm test` checks every file; `npm run test:dev-components` renders every step in Chrome.

## Illustrated collaboration journeys

Flows 7–12 demonstrate the collaboration contracts using the existing client frames.
Their conversations are authored illustrations, not captured host transcripts.
Each step names its `evals` (for example `["COL-17"]`); the page reads the current
status and recorded evidence from the same ledger as the Evals section. Follow
that link for the full contract, or follow a contract back to its demonstration.
Do not add `run` or `captures` to an illustration: those fields require actual
host observations. For these illustrations, the platform switch shows the same
conversation in the selected client frame, retaining the illustration label.
For other journeys, it continues to show actual captures or a missing-run notice.
A demonstrated interaction is not a claim that every branch of its linked eval
is pictured; the contract and evidence describe the complete verification.

Each collaboration eval now maps to a sequence of steps, including named paired
cases where the original verification used independent fixtures or arrival orders.
The Evals canvas renders those steps directly with their Given/When/Then and
falsifiers. The same steps remain editable in these journey files; there is no
second copy of the interactions for Evals.

`../collaboration-evidence.json` maps every COL ID to exact section headings in
the owning results ledger. The parser loads the original section text, including
request identities, Source revisions, validation and historical limitations.
The current checklist verdict is shown first; expandable verification records
preserve older failures and partial checkpoints without treating them as current
status. Add a heading mapping and linked journey steps when adding an eval.

### Continuing conversations and handoffs

A screen can also be `{ "conversation": { "who", "bot", "screens" } }`.
Its inner screens are ordered chat blocks and incoming notifications. The person
and client are always visible in the frame header; two conversation screens show
the two perspectives side by side. Retain the earlier exchanges that make the
next reply understandable. Do not copy an owner's private history into a teammate
panel. Named paired cases remain separate verification branches.

An incoming notification is `{ "notification": { "event", "summary", "from",
"to", "outcome", "references": [{ "label", "value" }] } }`. It appears between
chat turns at the point it arrives, rather than masquerading as an assistant's
reply to a new user prompt. Its expandable webhook details expose the event type,
outcome and contextual references. These are illustrations of the linked verified
callbacks, not an active subscription or a captured host UI.

Both screen types use the existing client frames and conversation bubbles. The
client selector changes the presentation while keeping each person's identity,
conversation and evidence intact. Notifications are inspectable on the canvas
and in the step-through view; ordinary live card previews remain inert.
