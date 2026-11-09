# Flows

The user journeys `#dev/components` shows, one JSON file per flow, named `<order>-<id>.json`. `bots.json` is the bot capability table. The page reads every file here, so adding or editing a flow needs no code.

Each flow is a Gherkin (BDD) journey, stored as JSON fields: a Feature (the flow's `title`, with its `story` as the description), then Given-When-Then scenarios. A scenario is `{ given, when, then, falsifier }`: the starting state, the one action, the observable outcome, and what would prove it false, which the copied `.feature` carries as a `# Falsifier:` comment. The page renders every flow as Gherkin and copies it as a `.feature` (`gherkin` in `../mcp-apps-index.mjs`); `npm test` checks that each copies as valid Gherkin.

A flow is `{ id, title, story, done, steps }`:

- `title` names the real bot when the flow happens in one.
- `story` is one line: who does what, and where.
- `done` is the scenario the whole flow must make true. The canvas shows it above the flow's steps; the step-through pins its Then as "Done when".

A step is `{ title, who, bot?, screens, given, when, then, falsifier, friction? }`:

- `bot` is `Grok Bot`, `Claude` or `ChatGPT`. Leave it out when the person is in a browser.
- `who` names the person taking the step; their chat turns carry it as their accessible name.
- `screens` holds one screen, or two where the step shows both (a chat turn, then the card it returns). A screen is one of:
  - `{ "card": "surface/state", "data": { "dotted.path": value } }`, a real MCP card from `SURFACES` in `../mcp-apps-index.mjs`, with `data` put over its fixture;
  - `{ "web": "key", "data": {...} }`, a real Studio component from `WEB_SCREENS` in `../McpAppsIndexWeb.tsx`;
  - `{ "chat": [{ "from": "person" | "bot", "text": "..." }] }`, a bot's turns;
  - `{ "wireframe": { "page", "title", "pill"?, "elements": [], "actions": [] } }`, a page outside Studio or not built yet;
  - `{ "missing": "The one sentence that must be true." }`.
- `given`, `when`, `then` and `falsifier` are the step's one scenario, one line each.
- `friction` is one sentence naming a real gap in the journey and its fix. Leave it out otherwise. It is our note on the journey, shown under the scenario and never in the copied Gherkin.

A step that has been run live shows what the run observed, verbatim: the bot's words, the card or page text, and its Given, When and Then. A step not yet run live is derived from the code, and a live run replaces it once it reaches that step. `bots.json` records what each host did in the latest live run.

`npm test` checks every file; `npm run test:dev-components` renders every step in Chrome.
