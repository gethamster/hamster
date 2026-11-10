// Studio's MCP Apps index: every card surface the view draws, each state it can be in, the cards' words, and a
// flow's Gherkin. The flows are data files in src/flows. The flows and the MCP canvas read this one registry, so a
// state is data handed to the real view, never a second copy of a card. Fixture names are files in
// src/mcp-apps/fixtures, the results the card harness (tests/chatgpt-app.browser.mjs) serves too. The house rules
// live in src/mcp-apps/AGENTS.md.

/** One word for one thing across every card, drawn as the pill or buttons that say it. A group of buttons leads with
 * the filled primary unless `outline`; `busy` draws them mid-action. */
export const VOCABULARY = [
  { pills: ["Proposal"], meaning: "Awaiting a decision" },
  { pills: ["Accepted guidance"], meaning: "Accepted and in force" },
  { pills: ["Rejected", "Retired", "Superseded"], meaning: "No longer in force" },
  { buttons: ["Accept", "Reject"], meaning: "Decide a proposal here" },
  { buttons: ["Accepting…", "Rejecting…"], busy: true, meaning: "The decision is on its way" },
  { buttons: ["Open in Studio"], meaning: "The card's Studio page" },
  { buttons: ["Review in Studio"], outline: true, meaning: "Decided in Studio, not here" },
  { buttons: ["Show more", "Show all"], outline: true, meaning: "More rows, or every row fullscreen" },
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
      { id: "review", label: "Review in Studio", result: "decision-proposal-review.shaped" },
      { id: "accepted", label: "Accepted", result: "decision-accepted.shaped" },
      { id: "rejected", label: "Rejected", result: "decision-rejected.shaped" },
      { id: "retired", label: "Retired", result: "decision-retired.shaped" },
      { id: "superseded", label: "Superseded", result: "decision-superseded.shaped" },
      { id: "not-found", label: "Not found", result: "refusal-not-found.shaped" },
    ],
  },
  {
    id: "decisions", name: "Decisions", tool: "open_decisions",
    states: [
      { id: "proposals", label: "You may decide", result: "decisions-open.shaped" },
      { id: "review", label: "Read only", result: "decisions-review.shaped" },
      { id: "empty", label: "Empty", result: "decisions-empty.shaped" },
      { id: "error", label: "Unavailable", result: "refusal-unavailable.shaped" },
    ],
  },
  {
    id: "search", name: "Find decisions", tool: "find_decisions",
    states: [
      { id: "results", label: "Results", result: "decisions-find.shaped", input: { query: "rollback" } },
      { id: "empty", label: "No match", result: "decisions-find-empty.shaped", input: { query: "kubernetes autoscaling" } },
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
      { id: "failed", label: "Failed", result: "capture-failed.shaped" },
    ],
  },
  {
    id: "thread", name: "Delivery thread", tool: "show_thread",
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
  },
  {
    id: "threads", name: "Delivery threads", tool: "show_thread",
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
 * `?flow=…&step=…` steps through one (the step counted from 1; the page falls back to every flow for an id no file
 * has, and to step 1 past the last), and `platform=…` shows the flows as run on one platform (the page falls back to
 * the flows as cast for an id bots.json doesn't list). `?view=web` and `?view=mcp` are the Components tab's two
 * canvases.
 */
export function parseIndexHash(hash) {
  const [path, query = ""] = hash.replace(/^#/, "").split("?");
  if (path !== "dev/components") return null;
  const params = new URLSearchParams(query);
  const named = params.get("view");
  const step = Number(params.get("step"));
  return { tab: named === "evals" ? "evals" : named === "brand" ? "brand" : named === "web" || named === "mcp" ? "components" : "flows", sub: named === "mcp" ? "mcp" : "web",
    flow: params.get("flow") ?? "", step: Number.isInteger(step) && step >= 1 ? step : 1, platform: params.get("platform") ?? "",
    ...(params.has("artboard") ? { artboard: params.get("artboard") } : {}),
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
    if (view.platform) params.set("platform", view.platform);
  }
  const query = params.toString();
  return `#dev/components${query ? `?${query}` : ""}`;
}

/** The name of a flow's own scenario, the one the whole journey must make true. */
export const DONE_SCENARIO = "The whole journey";

/** A flow as a Gherkin `.feature`: the Feature with its story, the flow's own scenario, then a scenario per step. Each
 * falsifier is a `# Falsifier:` comment under its scenario. This is what an agent is handed to make pass. */
export function gherkin(flow) {
  const scenario = (name, { given, when, then, falsifier }) =>
    [`  Scenario: ${name}`, `    Given ${given}`, `    When ${when}`, `    Then ${then}`, `    # Falsifier: ${falsifier}`].join("\n");
  return [`Feature: ${flow.title}`, `  ${flow.story}`, scenario(DONE_SCENARIO, flow.done), ...flow.steps.map(step => scenario(step.title, step))].join("\n\n") + "\n";
}
