// Studio's MCP Apps index: every card surface the view draws, each state it can be in, the cards' words, and how a
// flow's two layers line up. The flows are data files in src/flows. The flows and the MCP canvas read this one registry, so a
// state is data handed to the real view, never a second copy of a card. Fixture names are files in
// src/mcp-apps/fixtures, the results the card harness (tests/chatgpt-app.browser.mjs) serves too. The house rules
// live in src/mcp-apps/AGENTS.md.

/** One word for one thing across every card, drawn as the pill or buttons that say it. A group of buttons leads with
 * the filled primary unless `outline`; `busy` draws them mid-action. */
export const VOCABULARY = [
  { pills: ["Proposed"], meaning: "Awaiting a decision" },
  { pills: ["Accepted"], meaning: "Accepted and in force" },
  { pills: ["Rejected", "Archived", "Superseded"], meaning: "No longer in force" },
  { buttons: ["Accept", "Reject"], meaning: "Decide a proposal here" },
  { buttons: ["Accepting…", "Rejecting…"], busy: true, meaning: "The decision is on its way" },
  { buttons: ["Open in Hamster"], meaning: "The card's Hamster page" },
  { buttons: ["Connect"], meaning: "Start a sign-in outside the chat" },
  { buttons: ["Review in Hamster"], outline: true, meaning: "Decided in Hamster, not here" },
  { buttons: ["Show more", "Show all", "Show less"], outline: true, meaning: "More rows, or every row: fullscreen, else in place" },
];

/**
 * The surfaces. A state names its `result` fixture, or none for a card still loading; `input` is the tool's arguments;
 * `mode` pins a display mode; `act` is what the host does once the card shows (`click` a button by its label);
 * `calls` answers the card's own tool calls (a fixture name, or `hold` to leave the call running); `cancel` cancels
 * the call.
 */
export const SURFACES = [
  {
    id: "decision", name: "Decision", tool: "show_decision",
    states: [
      { id: "proposal", label: "Proposal", result: "decision-proposal.shaped" },
      { id: "accepting", label: "Accepting", result: "decision-proposal.shaped", act: { click: "Accept" }, calls: { decide_proposal: "hold" } },
      { id: "accepted-here", label: "Accepted here", result: "decision-proposal.shaped", act: { click: "Accept" }, calls: { decide_proposal: "decide:accepted", show_decision: "decision-accepted-here.shaped" } },
      { id: "receipt", label: "Receipt", result: "decision-accepted-here.shaped", mode: "fullscreen" },
      { id: "rejecting", label: "Rejecting", result: "decision-proposal.shaped", act: { click: "Reject" }, calls: { decide_proposal: "hold" } },
      { id: "refused", label: "Refused", result: "decision-proposal.shaped", act: { click: "Accept" }, calls: { decide_proposal: "decide:forbidden", show_decision: "decision-proposal.shaped" } },
      { id: "review", label: "Review in Hamster", result: "decision-proposal-review.shaped" },
      { id: "accepted", label: "Accepted", result: "decision-accepted.shaped" },
      { id: "rejected", label: "Rejected", result: "decision-rejected.shaped" },
      { id: "retired", label: "Archived", result: "decision-retired.shaped" },
      { id: "superseded", label: "Superseded", result: "decision-superseded.shaped" },
      { id: "not-found", label: "Not found", result: "refusal-not-found.shaped" },
    ],
  },
  {
    id: "decisions", name: "Decisions", tool: "open_decisions",
    states: [
      { id: "proposals", label: "Waiting on you", result: "decisions-open.shaped" },
      { id: "review", label: "Other proposals", result: "decisions-review.shaped" },
      { id: "empty", label: "Empty", result: "decisions-empty.shaped" },
      { id: "error", label: "Unavailable", result: "refusal-unavailable.shaped" },
    ],
  },
  {
    id: "capture", name: "Capture", tool: "capture",
    states: [
      { id: "sending", label: "Sending", input: { title: "Hold EU-Frankfurt at the 25% step" } },
      { id: "working", label: "Working", result: "capture-working.shaped", calls: { read: "hold" } },
      { id: "question", label: "Question", result: "capture-input-required.shaped", calls: { read: "hold" } },
      { id: "answering", label: "Answering", result: "capture-input-required.shaped", act: { click: "Keep both" }, calls: { read: "hold", update: "hold" } },
      { id: "completed", label: "Completed", result: "capture-completed.shaped", input: { title: "Hold EU-Frankfurt at the 25% step through Resolve week" } },
      { id: "nothing-proposed", label: "Nothing proposed", result: "capture-completed-nothing.shaped", input: { title: "Hold EU-Frankfurt at the 25% step through Resolve week" } },
      { id: "failed", label: "Failed", result: "capture-failed.shaped" },
      { id: "ask-cancelled", label: "Ask cancelled", result: "capture-cancelled.shaped" },
      { id: "failed-proposed", label: "Failed after proposing", result: "capture-failed-proposed.shaped", input: { title: "Hold EU-Frankfurt at the 25% step through Resolve week" } },
      { id: "cancelled", label: "Cancelled", input: { title: "Hold EU-Frankfurt at the 25% step through Resolve week" }, cancel: true },
    ],
  },
  {
    id: "message", name: "Message", tool: "show_message",
    states: [
      { id: "pending", label: "Waiting for you", result: "message-pending.shaped", calls: { read: "hold" } },
      { id: "acknowledging", label: "Acknowledging", result: "message-pending.shaped", act: { click: "Got it" }, calls: { read: "hold", update: "hold" } },
      { id: "acknowledged", label: "Got it", result: "message-acknowledged.shaped" },
      { id: "sent", label: "Sent by you", result: "message-sent.shaped" },
      { id: "not-found", label: "Not found", result: "refusal-not-found.shaped" },
    ],
  },
  {
    id: "source", name: "Source", tool: "show_source",
    states: [
      { id: "connect-github", label: "Connect GitHub", result: "source-connect-github.shaped", input: { service: "github" } },
      { id: "connecting", label: "Opening the sign-in", result: "source-connect-github.shaped", input: { service: "github" }, act: { click: "Connect" }, calls: { update: "hold" } },
      { id: "connect-subscription", label: "Connect Claude", result: "source-connect-claude.shaped", input: { service: "claude" } },
      { id: "connected", label: "Connected", result: "source-connected.shaped", input: { service: "github" } },
    ],
  },
  {
    id: "thread", name: "Thread", tool: "show_thread",
    states: [
      { id: "working", label: "Working", result: "thread-working.shaped" },
      { id: "question", label: "Needs input", result: "thread-question.shaped" },
      { id: "blocked", label: "Delivery blocked", result: "thread-blocked.shaped" },
      { id: "delivered", label: "Delivered", result: "thread-delivered.shaped" },
      { id: "verdict", label: "Verdict in progress", result: "thread-verdict.shaped" },
      { id: "available", label: "Change available", result: "thread-change-available.shaped" },
      { id: "submitting", label: "Submitting", result: "thread-change-available.shaped", act: { click: "Submit for review" }, calls: { submit_change: "hold" } },
      { id: "pending", label: "Awaiting approval", result: "thread-change-pending.shaped" },
      { id: "approving", label: "Approving", result: "thread-change-pending.shaped", act: { click: "Approve and merge" }, calls: { approve_change: "hold" } },
      { id: "merging", label: "Merging", result: "thread-change-merging.shaped" },
      { id: "merged", label: "Merged", result: "thread-change-merged.shaped" },
      { id: "held", label: "Held", result: "thread-change-held.shaped" },
      { id: "no-access", label: "No merge access", result: "thread-change-no-merge-access.shaped" },
      { id: "github-pending", label: "Pull request awaiting approval", result: "thread-change-github-pending.shaped" },
      { id: "conversation", label: "Conversation", result: "thread-conversation.shaped", mode: "fullscreen" },
      { id: "not-found", label: "Not found", result: "refusal-not-found.shaped" },
    ],
  },
  {
    id: "threads", name: "Threads", tool: "show_thread",
    states: [
      { id: "list", label: "Threads", result: "threads-list.shaped" },
      { id: "empty", label: "Empty", result: "threads-empty.shaped" },
    ],
  },
  {
    id: "guidance", name: "Guidance", tool: "get_guidance", input: { request: "Run the Frankfurt cutover 100% step" },
    states: [
      { id: "applies", label: "Applies", result: "guidance.shaped" },
      { id: "incomplete", label: "Incomplete", result: "guidance-incomplete.shaped" },
      { id: "empty", label: "Nothing applies", result: "guidance-empty.shaped" },
    ],
  },
  {
    id: "pending", name: "Before a result", tool: "show_decision",
    states: [
      { id: "loading", label: "Loading" },
      { id: "cancelled", label: "Cancelled", cancel: true },
      { id: "unavailable", label: "Unavailable", result: "refusal-unavailable.shaped" },
    ],
  },
];

/**
 * The view a hash names, or null when the hash isn't the index's. The Flows tab is the default and shows every flow;
 * `?flow=…&step=…` steps through one, counting the places in the view's lane from 1 (the page falls back to every flow
 * for an id no file has, and to the first place past the last), and `platform=…` shows the flows as recorded on one
 * platform (the page falls back to our journey for an id bots.json doesn't list), with `splices=1` laying our journey
 * over it. `?view=web` and `?view=mcp` are the Components tab's two canvases.
 */
export function parseIndexHash(hash) {
  const [path, query = ""] = hash.replace(/^#/, "").split("?");
  if (path !== "dev/components") return null;
  const params = new URLSearchParams(query);
  const named = params.get("view");
  const step = Number(params.get("step"));
  if (named === "tools") return { tab: "flows", sub: "web", flow: "", step: 1, platform: "", splices: false, artboard: "overview" };
  const overview = (!named || named === "matrix") && !params.get("flow") && (!params.get("artboard") || params.get("artboard") === "overview");
  let tab = "flows";
  if (named === "evals") tab = "evals";
  else if (named === "brand") tab = "brand";
  else if (named === "web" || named === "mcp") tab = "components";
  return { tab, sub: named === "mcp" ? "mcp" : "web",
    flow: params.get("flow") ?? "", step: Number.isInteger(step) && step >= 1 ? step : 1, platform: params.get("platform") ?? "",
    splices: params.get("splices") === "1",
    ...(params.has("artboard") ? { artboard: params.get("artboard") } : {}),
    ...(overview && params.get("overviewStep") ? { overviewStep: params.get("overviewStep") } : {}),
    ...(overview && named === "matrix" ? { mapView: "matrix" } : {}),
    ...(params.has("eval") ? { eval: params.get("eval") } : {}) };
}

/** The hash for a view, leaving out every default, so a shared link is as short as it can be. */
export function indexHash(view) {
  const params = new URLSearchParams();
  if (view.tab === "evals") {
    params.set("view", "evals");
    if (view.eval) params.set("eval", view.eval);
    if (view.platform) params.set("platform", view.platform);
  }
  else if (view.tab === "brand") params.set("view", "brand");
  else if (view.tab === "components") params.set("view", view.sub);
  else {
    if (view.flow) {
      params.set("flow", view.flow);
      if (view.step !== 1) params.set("step", String(view.step));
    }
    if (view.artboard) params.set("artboard", view.artboard);
    if (!view.flow && (!view.artboard || view.artboard === "overview") && view.mapView === "matrix") params.set("view", "matrix");
    if (view.sub === "web" && !view.flow && (!view.artboard || view.artboard === "overview") && view.overviewStep) {
      params.set("overviewStep", view.overviewStep);
    }
    if (view.platform) params.set("platform", view.platform);
    if (view.platform && view.splices) params.set("splices", "1");
  }
  const query = params.toString();
  return `#dev/components${query ? `?${query}` : ""}`;
}

/** The key of `observed` for runs recorded in a browser or in Studio, the same whatever bot the person uses. */
export const BROWSER = "browser";

/** The bots the page draws, each with a mark in `BOT_GLYPHS` (`McpAppsIndex.tsx`). */
export const BOT_NAMES = ["Grok Bot", "Grok", "Claude", "Claude Duet", "ChatGPT"];

/** Our journey's words with its bot filled in: `{bot}` is the step's cast bot, `{bot:<platform id>}` that platform's
 * bot, and either reads as the selected platform's bot when one is selected. */
export function fillBot(text, platforms, { cast, selected } = {}) {
  return text.replace(/\{bot(?::([a-z-]+))?\}/g, (whole, id) => (selected ?? platforms.find(item => item.id === (id ?? cast)))?.bot ?? whole);
}

/** The platform a flow's own words name by default: its first bot step's. A browser or Studio step, the title and the
 * story fill `{bot}` from it. */
export function flowCast(flow) {
  return flow.steps.find(step => step.cast)?.cast;
}

/** Whether a flow is an illustrated collaboration journey: its steps demonstrate evals and nothing was recorded. */
export const illustrated = flow => flow.steps.some(step => step.evals?.length);

/**
 * A flow as seen in one place, in order. With no place, our journey: each of our steps. On a platform, its ground
 * truth: each of our steps as recorded there (a bot step on that platform, a browser or Studio step in `browser`), a gap
 * where it never was, and the platform's own steps that aren't ours where they happened. An illustrated journey is
 * always its illustration.
 */
export function lane(flow, platform) {
  if (!platform || illustrated(flow)) return flow.steps.map(step => ({ kind: "intent", step }));
  const entries = flow.observed?.[platform] ?? [];
  // A step that isn't ours follows the recorded step before it, or opens the journey.
  const after = new Map();
  let anchor = "";
  for (const entry of entries) {
    if (entry.step) anchor = entry.step;
    else after.set(anchor, [...(after.get(anchor) ?? []), entry]);
  }
  const extra = id => (after.get(id) ?? []).map(entry => ({ kind: "observed", entry, on: platform }));
  return [...extra(""), ...flow.steps.flatMap(step => {
    const on = step.cast ? platform : BROWSER;
    const entry = (flow.observed?.[on] ?? []).find(item => item.step === step.id);
    return [entry ? { kind: "observed", entry, step, on } : { kind: "gap", step, on }, ...(step.cast ? extra(step.id) : [])];
  })];
}

/** Where a platform's ground truth departs from our journey, as the team's decision to make: one of ours never seen
 * there (add it or make it true), one of its own that isn't ours (remove it or adopt it), one whose run started from a
 * state other than our Given (run it again), or one seen but not as we intend. Only a recording that says
 * `departs: null` came out as ours; one that stopped short, or says nothing, is not taken as agreement. A browser or
 * Studio step is the same on every platform, so it is never a splice. */
export function splice(item) {
  if (item.on === BROWSER || item.kind === "intent") return undefined;
  if (item.kind === "gap") return "Expected, not observed";
  if (!item.entry.step) return "Not in our journey";
  if (item.entry.setup && item.entry.departs !== null) return "Not a fair run";
  return item.entry.departs === null && !item.entry.blocked ? undefined : "Differs from ours";
}

/** A place's state on its platform: recorded as ours, recorded and differing, recorded from a starting state other than
 * our Given (to run again), stopped short, never recorded there, or a step the platform took that isn't ours. Our
 * journey's own places have none. */
export function state(item) {
  if (item.kind === "intent") return undefined;
  if (item.kind === "gap") return "gap";
  if (item.entry.setup && item.entry.departs !== null) return "rerun";
  if (item.entry.blocked) return "blocked";
  if (!item.entry.step) return "extra";
  return item.entry.departs === null ? "ours" : "differs";
}

/** How many of our journey's bot steps a platform's recordings cover. */
export function seen(flow, platform) {
  const ours = flow.steps.filter(step => step.cast && !step.evals?.length);
  return { seen: ours.filter(step => (flow.observed?.[platform] ?? []).some(entry => entry.step === step.id)).length, of: ours.length };
}
