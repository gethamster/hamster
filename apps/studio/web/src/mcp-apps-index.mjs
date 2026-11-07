// Studio's MCP Apps index: every card surface the view draws, each state it can be in, the journey across channels,
// and the house rules the cards answer to. The journey and each surface's in-place row of states read this one
// registry, so a state is data handed to the real view, never a second copy of a card. Fixture names are files in
// src/mcp-apps/fixtures, the results the card harness (tests/chatgpt-app.browser.mjs) serves too.

/** The controls, each with its default first: theme for the whole page; display and width for an open surface's
 * cards (the journey always draws inline at 360). Width is the card frame's, in CSS pixels. */
export const AXES = {
  mode: [["inline", "Inline"], ["fullscreen", "Fullscreen"]],
  theme: [["light", "Light"], ["dark", "Dark"]],
  width: [["360", "360"], ["768", "768"], ["1440", "1440"]],
};

/** Repo files the rules' tables name. */
export const SOURCES = {
  css: "apps/studio/web/src/mcp-apps/view.css",
  words: "apps/studio/web/src/mcp-apps-cards.mjs (CARD_WORDS) and knowledge.mjs",
};

/** Linear's public writing on information architecture, kept to what applies to a chat card. */
export const LINEAR = [
  { id: "weight", rule: "Give the task the weight; let everything else recede.", quote: "not every element of the interface should carry equal visual weight.", url: "https://linear.app/now/behind-the-latest-design-refresh" },
  { id: "layout", rule: "Structure comes from layout and spacing, not lines and boxes.", quote: "gives users structure on the page without cluttering their view.", url: "https://linear.app/now/behind-the-latest-design-refresh" },
  { id: "decoration", rule: "Remove decoration that doesn’t help recognition.", quote: "removes unnecessary visual treatments like colored team icon backgrounds.", url: "https://linear.app/now/behind-the-latest-design-refresh" },
  { id: "place", rule: "Actions sit in the same place every time.", quote: "actions like sharing a page, copying a link, and opening a PR no longer appeared in predictable places.", url: "https://linear.app/now/behind-the-latest-design-refresh" },
  { id: "state", rule: "State, actions and properties each get one clear slot.", quote: "The current view, available actions, and meta properties are now presented more clearly.", url: "https://linear.app/changelog/2024-03-20-new-linear-ui" },
  { id: "scan", rule: "Titles are written to be scanned among other cards.", quote: "The title should be easy to scan, since most people will read it on a list or board in the context of other issues.", url: "https://linear.app/method/write-issues-not-user-stories" },
  { id: "disclosure", rule: "Detail is optional and one step away.", quote: "Descriptions should be optional–not required–and can include relevant thoughts or context as well as links to deeper discussions.", url: "https://linear.app/method/write-issues-not-user-stories" },
  { id: "words", rule: "Use plain, established words; the same word for the same thing.", quote: "Don’t invent terms if possible, as these can confuse and have different meanings in different teams.", url: "https://linear.app/method/introduction" },
  { id: "grid", rule: "Align everything to one grid; it is felt, not noticed.", quote: "I also spent time aligning labels, icons, and buttons, both vertically and horizontally in the sidebar and tabs.", url: "https://linear.app/now/how-we-redesigned-the-linear-ui" },
];

/** The rules every card answers to. `why` is the reason the rule exists; `source` is the repo code or doc that holds it. */
export const RULES = [
  { id: "match", rule: "Match Studio; never invent a new look.", why: "The card is a surface of the same product, so it reuses Studio’s components, words, avatar, pills and chips. Hosts supply only color and font.", source: "cards/shared.tsx (Studio’s Button, StatusPill, ListRow, PersonAvatar)" },
  { id: "host", rule: "Host chrome and fonts come from ChatGPT and Claude, not from us.", why: "Each host draws its own frame, titles and expand, and loads its own typefaces; the view only maps the style variables it is sent.", source: "mcp-apps/bridge.ts applyHostContext" },
  { id: "pill", rule: "The status pill sits beside the title, on its first line.", why: "State is the first question a card answers, so it reads with the title, not under it. At 480px and narrower it drops to its own line so a longer state doesn’t change the card’s height.", source: "view.css .mcp-apps-heading", linear: "state" },
  { id: "pills", rule: "Pills and affordances carry the information, not prose.", why: "A sentence like “waiting for a person to review” repeats what a pill says in fewer words.", source: "cards/shared.tsx Heading", linear: "decoration" },
  { id: "expand", rule: "Expand is a small icon button at the top right, on the title’s first line.", why: "It is a way into more detail, not an action on the object, so it never sits in the button row.", source: "cards/shared.tsx ExpandButton", linear: "disclosure" },
  { id: "actions", rule: "At most two actions inline, primary first.", why: "A card answers one job; a third button means the card is doing two.", source: "cards/shared.tsx Actions (max = 2)", linear: "place" },
  { id: "primary", rule: "One filled primary; any other action is outline.", why: "Two filled buttons compete for the same click.", source: "view.css .mcp-apps-primary / .mcp-apps-secondary", linear: "weight" },
  { id: "shapes", rule: "Buttons are pills; chips and tags are not.", why: "A chip’s full title may wrap to two lines, and a pill would make a lozenge.", source: "view.css --sb-button-radius, --sb-chip-radius" },
  { id: "chips", rule: "One meaning-carrying relation chip inline; the rest fold into +N.", why: "The relation that changes how to read the card is worth a slot; the others are detail.", source: "cards/Decision.tsx ChipRow" },
  { id: "byline", rule: "The person is a byline at the action row’s end, not a chip.", why: "The person isn’t interactive, so they shouldn’t look like a control.", source: "cards/Decision.tsx Byline" },
  { id: "density", rule: "Inline: at most 4–5 data points in three blocks, no nested scroll, no drill-in.", why: "Hosts show cards inside a conversation; more than that is a page, and pages are fullscreen.", source: "cards/Decision.tsx Compact; view.css (an inline card never scrolls)", linear: "disclosure" },
  { id: "gap", rule: "One block gap (--space-3) between stacked blocks; --space-4 card padding.", why: "Equal gaps make blocks read as one card; text blocks trim their leading so the gaps measure equal.", source: "view.css .mcp-apps-card", linear: "grid" },
  { id: "type", rule: "Title follows the host’s type; two weights inline; no underline at rest.", why: "The card sits in the host’s conversation, so its heading matches the host’s.", source: "view.css --sb-title" },
  { id: "scale", rule: "One text scale on tokens, a 4px grid, no raw px, text at least 12px.", why: "Mismatched sizes read as two products.", source: "src/index.css --space-*, --text-*" },
  { id: "words", rule: "Sentence case, plain words, one vocabulary from one source.", why: "The same thing gets the same word in the pill, the button, the byline and Studio’s Activity.", source: "mcp-apps-cards.mjs CARD_WORDS, THREAD_WORDS", linear: "words" },
  { id: "images", rule: "Images live in the card as widget-only data, never as a URL for the model.", why: "A private image URL shows as unverified in ChatGPT, and a link leaks to anyone a chat is shared with.", source: "server system_mcp/server.rs with_walkthrough; mcp_apps.rs WALKTHROUGH_META" },
  { id: "filler", rule: "No fake affordances, empty containers or helper text that repeats the heading.", why: "Every element must do work.", source: ".agents/skills/interface-design/SKILL.md", linear: "decoration" },
  { id: "targets", rule: "Targets at least 24px for a pointer and 44px on touch.", why: "Host accessibility guidelines bind under the house look.", source: "view.css --sb-icon" },
];

/** The inline card's slots, top to bottom. Every card fills them in this order and leaves out what it doesn't need. */
export const ANATOMY = [
  { slot: "Heading row", holds: "Title, status pill beside it, Expand at the end.", never: "A second line of status, provenance prose, icons before the title." },
  { slot: "Reason line", holds: "Muted type label, then why it holds (three-line clamp); a rejecting or retiring person’s note in its place.", never: "Who proposed it as a sentence, dates in prose." },
  { slot: "Chip row", holds: "One relation chip, folding the rest into +N.", never: "A row per relation, truncated titles, the person as a chip." },
  { slot: "Notice", holds: "A failed action’s reason, worded by Studio, above the actions.", never: "Success toasts, decorative status." },
  { slot: "Action row", holds: "At most two buttons, primary first; the byline at the end.", never: "Expand, a third button, two filled buttons." },
];

/** The spacing and type every card uses, as view.css sets them. No card adds its own. */
export const TOKENS = [
  { use: "Card padding", token: "--space-4" },
  { use: "Gap between inline blocks", token: "--space-3" },
  { use: "Title and pill", token: "--space-1 row, --space-2 column" },
  { use: "Fullscreen column gap", token: "--space-6" },
  { use: "Inline title", token: "Host heading size and semibold, else --text-body at --weight-medium" },
  { use: "Fullscreen title", token: "--font-section-heading" },
  { use: "Weights inline", token: "--weight-regular, --weight-medium" },
  { use: "Buttons", token: "--sb-button-radius (--radius-pill, or the host’s control radius)" },
  { use: "Chips and tags", token: "--sb-chip-radius (--radius-control), --sb-edge inset" },
  { use: "Icon target", token: "--sb-icon (--height-control-sm; 44px on touch)" },
];

/** What inline shows and what waits for fullscreen. */
export const DISCLOSURE = {
  inline: ["Title and status", "One reason line", "One relation chip", "At most two actions"],
  fullscreen: ["Host title and Open in Studio in a top bar", "Labelled facts (who, applies to, superseded by)", "Why, the full body, every relation, the activity", "Accept and Reject in a footer outside the scroll"],
  source: "cards/Decision.tsx Compact and DecisionDetail",
};

/** One word for one thing across every card. `where` names the cards that use it. */
export const VOCABULARY = [
  { kind: "State", word: "Proposal", meaning: "Awaiting a decision", where: "decision, decisions" },
  { kind: "State", word: "Accepted guidance", meaning: "Accepted and in force", where: "decision, decisions, guidance" },
  { kind: "State", word: "Rejected · Retired · Superseded", meaning: "No longer in force, and why", where: "decision" },
  { kind: "Action", word: "Accept · Reject", meaning: "Decide a proposal here", where: "decision" },
  { kind: "Action", word: "Accepting… · Rejecting…", meaning: "The decision is on its way", where: "decision" },
  { kind: "Action", word: "Open in Studio", meaning: "The card’s Studio page", where: "every card" },
  { kind: "Action", word: "Review in Studio", meaning: "A proposal decided in Studio, not here", where: "decision, capture" },
  { kind: "Action", word: "Show more · Show all", meaning: "More rows inline, or every row fullscreen", where: "decisions, threads, guidance" },
];

/** What the house hasn't decided. Each stays open until the product owner decides it. */
export const OPEN_DECISIONS = [
  { id: "eyebrow", question: "Does a card carry an eyebrow or source line above its title (“Decision · Tessera”)?", today: "No card has one; the host names the app." },
  { id: "list-title", question: "Do list cards (decisions, threads, guidance) get a heading row with a title?", today: "Only a find result has one; the others start with their rows." },
  { id: "thread-states", question: "Which words are a thread’s states?", today: "The pill shows the server’s attention state as it comes (“Working”, “Done”, “Needs input”); no house list exists." },
];

/**
 * The surfaces. A state names its `result` fixture, or none for a card still loading; `input` is the tool's arguments;
 * `mode` pins a display mode; `act` is what the host does once the card shows (`click` a button by its label);
 * `calls` answers the card's own tool calls (a fixture name, or `hold` to leave the call running); `cancel` cancels
 * the call. `deviates` names a rule the card breaks today, as seen in that state.
 */
export const SURFACES = [
  {
    id: "decision", name: "Decision", tool: "show_decision",
    job: "Read one decision and, for a proposal you may decide, accept or reject it without leaving the chat.",
    actions: [["Proposal you may decide", "Accept (primary), Reject"], ["Proposal decided in Studio", "Review in Studio"], ["Accepted, rejected, retired, superseded", "Open in Studio"], ["Refused", "Open in Studio, with Studio’s reason above it"]],
    states: [
      { id: "proposal", label: "Proposal", result: "decision-proposal.shaped" },
      { id: "accepting", label: "Accepting", result: "decision-proposal.shaped", act: { click: "Accept" }, calls: { decide_proposal: "hold" } },
      { id: "accepted-here", label: "Accepted here", result: "decision-proposal.shaped", act: { click: "Accept" }, calls: { decide_proposal: "decide:accepted", show_decision: "decision-accepted-here.shaped" } },
      { id: "receipt", label: "Receipt", result: "decision-accepted-here.shaped", mode: "fullscreen" },
      { id: "rejecting", label: "Rejecting", result: "decision-proposal.shaped", act: { click: "Reject" }, calls: { decide_proposal: "hold" } },
      { id: "refused", label: "Refused", result: "decision-proposal.shaped", act: { click: "Accept" }, calls: { decide_proposal: "decide:forbidden", show_decision: "decision-proposal.shaped" } },
      { id: "review", label: "Review in Studio", result: "decision-proposal-review.shaped" },
      { id: "accepted", label: "Accepted", result: "decision-accepted.shaped" },
      { id: "rejected", label: "Rejected", result: "decision-rejected.shaped" },
      { id: "retired", label: "Retired", result: "decision-retired.shaped" },
      { id: "superseded", label: "Superseded", result: "decision-superseded.shaped" },
      { id: "not-found", label: "Not found", result: "refusal-not-found.shaped" },
    ],
    deviates: [
      { state: "receipt", rule: "words", note: "Activity says “Approved this version…” where the pill and button say Accept." },
      { state: "not-found", rule: "words", note: "“isn't” is typed with a straight apostrophe; Studio’s copy uses ’." },
    ],
  },
  {
    id: "decisions", name: "Decisions", tool: "open_decisions",
    job: "See what’s waiting for a decision, then what the team has decided.",
    actions: [["Any list", "Open in Studio (primary), Show all when more rows exist"], ["Fullscreen", "A row opens its decision in place"]],
    states: [
      { id: "proposals", label: "You may decide", result: "decisions-open.shaped" },
      { id: "review", label: "Read only", result: "decisions-review.shaped" },
      { id: "empty", label: "Empty", result: "decisions-empty.shaped" },
      { id: "error", label: "Unavailable", result: "refusal-unavailable.shaped" },
    ],
  },
  {
    id: "search", name: "Find decisions", tool: "find_decisions",
    job: "Answer “what did we decide about X” with the matching decisions and their standing.",
    actions: [["Any result", "Open in Studio (primary), Show more when more rows exist"]],
    states: [
      { id: "results", label: "Results", result: "decisions-find.shaped", input: { query: "rollback" } },
      { id: "empty", label: "No match", result: "decisions-find-empty.shaped", input: { query: "kubernetes autoscaling" } },
    ],
  },
  {
    id: "capture", name: "Capture", tool: "capture",
    job: "Turn something said in chat into a proposal, answering Discovery’s questions on the way.",
    actions: [["Working", "None"], ["Question", "Its options as buttons (up to three), else answer in chat"], ["Completed", "Review in Studio"], ["Failed", "None"]],
    states: [
      { id: "sending", label: "Sending", input: { title: "Hold EU-Frankfurt at the 25% step" } },
      { id: "working", label: "Working", result: "capture-working.shaped", calls: { read: "hold" } },
      { id: "question", label: "Question", result: "capture-input-required.shaped", calls: { read: "hold" } },
      { id: "answering", label: "Answering", result: "capture-input-required.shaped", act: { click: "Keep both" }, calls: { read: "hold", update: "hold" } },
      { id: "completed", label: "Completed", result: "capture-completed.shaped", input: { title: "Hold EU-Frankfurt at the 25% step through Resolve week" } },
      { id: "failed", label: "Failed", result: "capture-failed.shaped" },
    ],
    deviates: [
      { state: "working", rule: "pill", note: "The pill holds elapsed time, not a state." },
      { state: "question", rule: "pill", note: "The title is the state; there is no pill." },
      { state: "question", rule: "actions", note: "Allows up to three option buttons." },
      { state: "completed", rule: "pills", note: "“Proposed, waiting for a person to review” is prose where a Proposal pill would do." },
      { state: "failed", rule: "pill", note: "The title is the state; there is no pill." },
    ],
  },
  {
    id: "thread", name: "Delivery thread", tool: "show_thread",
    job: "Know where a piece of delivery work stands, and open what it delivered.",
    actions: [["Working or waiting", "Open in Studio"], ["Delivered", "Open pull request (primary), Open preview"], ["Change available", "Submit for review (primary), Open preview"],
      ["Change awaiting approval", "Approve and merge (primary), Open preview; Review in Releases without merge access"], ["Merging, merged, held", "Open preview or Open in Releases"]],
    states: [
      { id: "working", label: "Working", result: "thread-working.shaped" },
      { id: "question", label: "Needs input", result: "thread-question.shaped" },
      { id: "blocked", label: "Delivery blocked", result: "thread-blocked.shaped" },
      { id: "delivered", label: "Delivered", result: "thread-delivered.shaped" },
      { id: "available", label: "Change available", result: "thread-change-available.shaped" },
      { id: "submitting", label: "Submitting", result: "thread-change-available.shaped", act: { click: "Submit for review" }, calls: { submit_change: "hold" } },
      { id: "pending", label: "Awaiting approval", result: "thread-change-pending.shaped" },
      { id: "approving", label: "Approving", result: "thread-change-pending.shaped", act: { click: "Approve and merge" }, calls: { approve_change: "hold" } },
      { id: "merging", label: "Merging", result: "thread-change-merging.shaped" },
      { id: "merged", label: "Merged", result: "thread-change-merged.shaped" },
      { id: "held", label: "Held", result: "thread-change-held.shaped" },
      { id: "no-access", label: "No merge access", result: "thread-change-no-merge-access.shaped" },
      { id: "github-pending", label: "Pull request awaiting approval", result: "thread-change-github-pending.shaped" },
      { id: "not-found", label: "Not found", result: "refusal-not-found.shaped" },
    ],
    deviates: [{ state: "not-found", rule: "words", note: "“isn't” is typed with a straight apostrophe; Studio’s copy uses ’." }],
  },
  {
    id: "threads", name: "Delivery threads", tool: "show_thread",
    job: "See the project’s delivery threads and open one.",
    actions: [["Any list", "Open in Studio (primary), Show more when more rows exist"]],
    states: [
      { id: "list", label: "Threads", result: "threads-list.shaped" },
      { id: "empty", label: "Empty", result: "threads-empty.shaped" },
    ],
  },
  {
    id: "guidance", name: "Guidance", tool: "get_guidance", input: { request: "Run the Frankfurt cutover 100% step" },
    job: "Before work starts, see the decisions and methods it must follow.",
    actions: [["Any", "Open in Studio (primary), Show all when more applies"]],
    states: [
      { id: "applies", label: "Applies", result: "guidance.shaped" },
      { id: "incomplete", label: "Incomplete", result: "guidance-incomplete.shaped" },
      { id: "empty", label: "Nothing applies", result: "guidance-empty.shaped" },
    ],
  },
  {
    id: "pending", name: "Before a result", tool: "show_decision",
    job: "Hold the card’s place while the call runs, then say plainly if it didn’t.",
    actions: [["Loading", "None"], ["Cancelled", "Open in Studio"], ["Unavailable", "None; the reason says to try again"]],
    states: [
      { id: "loading", label: "Loading" },
      { id: "cancelled", label: "Cancelled", cancel: true },
      { id: "unavailable", label: "Unavailable", result: "refusal-unavailable.shaped" },
    ],
  },
];

/** The journey across hosts: one column per step, one row per channel. A cell is the real card at that step (`card`:
 * surface/state, the same bare card ChatGPT and Claude show), the event a channel receives (`event`: its text is generated from the
 * server's event summaries into mcp-apps/event-summaries.json), a gap (`gap`), or null where the row's note already
 * says it. A gap or note names the server test that proves it (`test`: file and function), so closing a gap fails
 * that test and the cell changes in the same change. One cell, Grok Bot's attachments, is host behaviour no test here
 * can see, and says so (`observed`). */
const NO_CARD_ACTION = "system_mcp/mcp_apps/tests.rs mcp_apps_surface_is_gated";
const NOT_RELEASED = { gap: "Not built: notified when released", test: "system_mcp/events/observe.rs no_event_announces_a_release" };
const NO_CHANGE_ACTION = { gap: "No way to submit or approve: change actions are card-only", test: NO_CARD_ACTION };
export const JOURNEY = {
  steps: ["Capture", "Proposal", "Decision", "Running", "Needs input", "Delivered", "Review", "Approve and merge", "Merged", "Released"],
  rows: [
    { id: "card", name: "Card", cells: [
      { card: "capture/working" }, { card: "decision/proposal" }, { card: "decision/accepted-here" }, { card: "thread/working" },
      { card: "thread/question" }, { card: "thread/delivered" }, { card: "thread/available" }, { card: "thread/pending" },
      { card: "thread/merged" }, NOT_RELEASED,
    ] },
    { id: "dots", name: "dots", note: "MCP Events as text; in ChatGPT, a delivered or moved thread’s event names its card call, and a decision’s card opens on request",
      test: "system_mcp/events/observe.rs a_delivered_thread_event_offers_its_card", cells: [
      { event: "discovery.updated progress" }, { event: "decision.requested requested" }, { event: "decision.requested accepted" },
      { event: "thread.updated started" }, { event: "thread.updated question" }, { event: "thread.updated completed" },
      { gap: "No event until the change is submitted", test: "system_mcp/events/observe.rs a_thread_change_is_news_once_submitted" },
      { event: "thread.updated submitted" }, { event: "thread.updated merged" }, NOT_RELEASED,
    ] },
    { id: "text", name: "Text agents (Grok Bot, Codex)", note: "Tool result as JSON text (a thread’s adds a next-step line); the model writes its own reply",
      test: "system_mcp/mcp_apps/tests.rs every_card_result_carries_its_text_and_studio_url", cells: [
        null, null, { gap: "No card action", test: NO_CARD_ACTION }, null, null,
        { text: "Grok Bot attaches the walkthrough images", observed: "Grok Bot attaches a result’s image blocks itself" },
        NO_CHANGE_ACTION, NO_CHANGE_ACTION, null, NOT_RELEASED,
      ] },
  ],
};

/** The view a hash names (`#dev/components?surface=…&state=…&theme=…`), or null when the hash isn't the index's.
 * Unknown values fall back to their defaults, an unknown surface to none, and an unknown state to the surface's first. */
export function parseIndexHash(hash) {
  const [path, query = ""] = hash.replace(/^#/, "").split("?");
  if (path !== "dev/components") return null;
  const params = new URLSearchParams(query);
  const pick = axis => AXES[axis].some(([id]) => id === params.get(axis)) ? params.get(axis) : AXES[axis][0][0];
  const surface = SURFACES.find(item => item.id === params.get("surface"));
  const state = surface && (surface.states.find(item => item.id === params.get("state")) ?? surface.states[0]);
  return { surface: surface?.id ?? "", state: state?.id ?? "", rules: params.get("view") === "rules",
    mode: pick("mode"), theme: pick("theme"), width: pick("width") };
}

/** The hash for a view, leaving out every control at its default, so a shared link is as short as it can be. */
export function indexHash(view) {
  const params = new URLSearchParams();
  if (view.surface) {
    params.set("surface", view.surface);
    params.set("state", view.state);
  }
  if (view.rules) params.set("view", "rules");
  for (const axis of Object.keys(AXES)) if (view[axis] !== AXES[axis][0][0]) params.set(axis, view[axis]);
  const query = params.toString();
  return `#dev/components${query ? `?${query}` : ""}`;
}
