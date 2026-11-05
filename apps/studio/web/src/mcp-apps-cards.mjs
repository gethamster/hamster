// MCP Apps card models: each card tool's structuredContent, shaped for the view in src/mcp-apps.
// The server declares each result's kind and title in `_meta["supabuild/card"]` and sorts its lists.
import { capitalize, knowledgeHash, knowledgeRoute, receiptChannel, receiptVerb, RELATION_ORDER, relationLabel, standingLabel } from "./knowledge.mjs";
import { splitFrontmatter } from "./markdown.mjs";
import { displayTitle } from "./display-title.mjs";

export const INLINE_ROWS = 3;
export const MORE_ROWS = 8;
const text = value => typeof value === "string" ? value.trim() : "";
const list = value => Array.isArray(value) ? value : [];
const object = value => value && typeof value === "object" && !Array.isArray(value) ? value : {};

/** The card the server declared for a result: `{kind, title}`, or empty strings. */
export function cardMeta(result) {
  const meta = object(object(object(result)._meta)["supabuild/card"]);
  return { kind: text(meta.kind), title: text(meta.title) };
}

const NOT_FOUND = {
  decision: "This decision isn't in this project, or you can't see it.",
  thread: "This thread isn't in this project, or you can't see it.",
};

export function refusal(result, kind) {
  const error = object(object(object(result).structuredContent).error);
  const code = typeof error.code === "string" ? error.code : "refused";
  const message = (code === "not_found" && NOT_FOUND[kind]) || (code === "invalid_input" && "This request couldn't be read. Ask again in other words.");
  if (message) return { kind: "error", code, message, hint: "" };
  return {
    kind: "error",
    code,
    message: (code === HOST_REFUSED && "This host couldn't run that.") || text(error.message) || "Studio could not complete this request.",
    hint: code === "unavailable" || code === HOST_REFUSED ? "Try again in a moment." : "",
  };
}

/** A document's Studio URL, built from another URL in the same project. */
export function documentUrl(studioUrl, id, revision) {
  if (!studioUrl) return "";
  try {
    const url = new URL(studioUrl);
    const { project } = knowledgeRoute(url.hash);
    if (!project) return "";
    return `${url.origin}/#${knowledgeHash({ project, doc: id, revision })}`;
  } catch {
    return "";
  }
}

/** A knowledge type people can read beside a decision ("Intent"), or "" for a decision or an untyped document.
 * open_decisions also lists captured intents, so rows and the decision card name any other type. */
export function typeLabel(type) {
  return /^decision$/i.test(text(type)) ? "" : capitalize(text(type));
}

/** Who published a proposal's current content, or null; never an actor id. */
function proposer(value) {
  const data = object(value);
  return text(data.actor) ? { actor: text(data.actor), at: text(data.at) } : null;
}

function decisionRow(item) {
  const data = object(item);
  return {
    id: text(data.id),
    title: displayTitle(data, "Untitled decision"),
    typeLabel: typeLabel(data.type),
    standing: text(data.standing) || "reference",
    // Why it holds reads better than the body's first line ("Owner: …"), so the row leads with the rationale.
    snippet: (text(data.rationale) || text(data.snippet)).split("\n")[0].trim(),
    proposedBy: proposer(data.proposedBy),
    studioUrl: text(data.studioUrl),
  };
}

/** A list row's line under its title. When the person can decide here (`canDecide`, the list's), a proposal is flagged
 * for their decision ("Jordan Kim · for your decision"); otherwise it names who proposed it. Any other row says why it
 * holds, after its type when that isn't Decision. */
export function rowMeta(row, canDecide) {
  const by = row.proposedBy?.actor;
  if (row.standing === "proposed" && canDecide) return { forYou: true, text: by ? `${by} · for your decision` : "For your decision" };
  if (row.standing === "proposed") return { forYou: false, text: by ? `Proposed by ${by}` : "Proposal" };
  return { forYou: false, text: [row.typeLabel, row.snippet].filter(Boolean).join(" · ") };
}

/** Decisions in the server's order: open_decisions, or find_decisions when the result names its query.
 * `total` counts open_decisions' rows before the server's limit. */
export function decisionsCard(data) {
  const source = object(data);
  const decisions = list(source.decisions).map(decisionRow);
  return {
    kind: "decisions",
    mode: typeof source.query === "string" ? "find" : "open",
    query: text(source.query),
    decisions,
    total: typeof source.total === "number" ? source.total : decisions.length,
    canDecide: source.canDecide === true,
    studioUrl: text(source.studioUrl),
  };
}


/** A person's decision on the document, newest first: what they did, who, when, through which channel and why. */
function receipt(item) {
  const data = object(item);
  return { id: text(data.id), action: text(data.action), actor: text(data.actor) || "Someone", at: text(data.at), channel: text(data.channel), note: text(data.rationale) };
}

export function decisionCard(data) {
  const source = object(data);
  const doc = object(source.document);
  const { meta, body } = splitFrontmatter(typeof doc.content === "string" ? doc.content : "");
  const studioUrl = text(doc.studioUrl);
  const links = object(source.links);
  const chip = direction => link => {
    const target = object(object(link).document);
    const rel = text(object(link).rel);
    const label = relationLabel(rel, direction);
    if (!label || !text(target.id)) return null;
    return {
      rel, direction, label, id: text(target.id), title: displayTitle(target),
      standing: text(target.standing) || "reference", status: text(target.status),
      studioUrl: documentUrl(studioUrl, text(target.id), text(target.revision) || undefined),
    };
  };
  return {
    kind: "decision",
    document: {
      id: text(doc.id),
      title: displayTitle(doc, "Untitled decision"),
      typeLabel: typeLabel(doc.type),
      standing: text(doc.standing) || "reference",
      rationale: text(doc.rationale),
      appliesTo: list(doc.appliesTo).map(text).filter(Boolean),
      body: body.trim(),
      status: text(meta.find(([key]) => key === "supabuild.status")?.[1]),
      studioUrl,
    },
    links: [...list(links.outgoing).map(chip("outgoing")), ...list(links.backlinks).map(chip("backlink"))].filter(Boolean)
      .sort((a, b) => RELATION_ORDER.indexOf(a.rel) - RELATION_ORDER.indexOf(b.rel)),
    receipts: list(source.receipts).map(receipt).filter(item => item.action),
    proposedBy: proposer(source.proposedBy),
    revision: text(source.revision),
    canDecide: source.canDecide === true,
  };
}

/** The lifecycle words a decided document's frontmatter records. A standing alone reads "Historical" for each. */
const OUTCOME_LABELS = { rejected: "Rejected", retired: "Retired", superseded: "Superseded" };

/** "Nov 5" (or "Nov 5, 2025" in another year) in the host's locale; "" for a missing or bad time. */
export function shortDate(at, locale = undefined, now = new Date()) {
  const date = new Date(at);
  if (!at || Number.isNaN(date.getTime())) return "";
  const year = date.getFullYear() === now.getFullYear() ? undefined : "numeric";
  return date.toLocaleDateString(locale, { month: "short", day: "numeric", year });
}

/** Who stands behind the document now, in knowledge.mjs's receipt words: the newest decision on it ("accepted",
 * "rejected", "retired") with its channel and note, or for a proposal who proposed it ("proposed"). */
function provenance(card) {
  const latest = card.receipts[0];
  if (card.document.standing === "proposed") return card.proposedBy ? { verb: "proposed", actor: card.proposedBy.actor, at: card.proposedBy.at, channel: "", note: "" } : null;
  if (!latest) return null;
  return { verb: receiptVerb(latest.action), actor: latest.actor, at: latest.at, channel: receiptChannel(latest.channel), note: latest.note };
}

/** A decision's pill: what happened to it when its frontmatter says so, else its standing. */
export function decisionLabel(document) {
  return OUTCOME_LABELS[document.status] ?? standingLabel(document.standing);
}

const is = (link, rel, direction) => link.rel === rel && link.direction === direction;

/** The one relation the inline card names, in full: what replaced the document once that holds; else what it replaces;
 * else, for a proposal, what constrains it. */
export function meaningLink(card) {
  const replacedBy = card.links.find(link => is(link, "supersedes", "backlink") && (link.standing === "accepted" || card.document.status === "superseded"));
  const replaces = card.links.find(link => is(link, "supersedes", "outgoing"));
  const constrainedBy = card.document.standing === "proposed" ? card.links.find(link => is(link, "constrained_by", "outgoing")) : undefined;
  return replacedBy ?? replaces ?? constrainedBy ?? null;
}

/** Whether `link` is what replaced the document: the chip that leads a superseded card. */
export function replacesThis(link) {
  return !!link && is(link, "supersedes", "backlink");
}

/** The links of each relation and direction (`key`, such as "constrained_by:backlink"), in the card's link order,
 * leaving out `except` (a link the card already shows). `label` is for display only. */
export function relationGroups(links, except = null) {
  const groups = new Map();
  for (const link of links) {
    if (link === except) continue;
    const key = `${link.rel}:${link.direction}`;
    if (!groups.has(key)) groups.set(key, { key, label: link.label, links: [] });
    groups.get(key).links.push(link);
  }
  return [...groups.values()];
}

const APPLIES_TO_SHOWN = 2;

/** The card's briefing as styled parts: who decides or decided it and when, a rejecting or retiring person's note, and
 * where it applies (two slugs, then "and N more"). `lead` is a proposal's opening ("You decide this."), `actor` the
 * clause naming a person ("Sarah Chen accepted this"), `slug` one Applies to tag; the rest is plain text. */
export function briefing(card, locale = undefined, now = new Date()) {
  const parts = [];
  const push = (kind, value) => parts.push({ kind, text: value });
  const on = at => { const date = shortDate(at, locale, now); return date ? ` on ${date}` : ""; };
  const who = provenance(card);
  if (card.document.standing === "proposed") {
    push("lead", card.canDecide ? "You decide this." : "Waiting for someone who can accept it.");
    if (who) { push("text", " "); push("actor", `${who.actor} proposed it`); push("text", `${on(who.at)}.`); }
  } else if (who) {
    push("actor", `${who.actor} ${who.verb} this`);
    const said = `${on(who.at)}${who.channel ? ` ${who.channel}` : ""}`;
    push("text", who.note && who.verb !== "accepted" ? `${said}: “${who.note}”` : `${said}.`);
  }
  const tags = card.document.appliesTo;
  if (tags.length) {
    const shown = tags.slice(0, APPLIES_TO_SHOWN);
    push("text", `${parts.length ? " " : ""}Applies to `);
    shown.forEach((tag, index) => {
      if (index) push("text", index === shown.length - 1 && tags.length === shown.length ? " and " : ", ");
      push("slug", tag);
    });
    push("text", tags.length > shown.length ? ` and ${tags.length - shown.length} more.` : ".");
  }
  return parts;
}

/** Fullscreen's fact block, one labelled row each: who stands behind it ("Accepted" · "Sarah Chen · Nov 5 · in
 * Studio", or "Replaced by" and what replaced it), where it applies, and how many documents it relates to (each
 * counted once, whatever the number of relations to it). */
export function decisionFacts(card, locale = undefined, now = new Date()) {
  const facts = [];
  const named = meaningLink(card);
  const who = provenance(card);
  if (replacesThis(named)) facts.push({ kind: "link", label: named.label, link: named });
  else if (who) facts.push({ kind: "who", label: capitalize(who.verb), text: [who.actor, shortDate(who.at, locale, now), who.channel].filter(Boolean).join(" · ") });
  if (card.document.appliesTo.length) facts.push({ kind: "tags", label: "Applies to", tags: card.document.appliesTo });
  const documents = new Set(card.links.map(link => link.id)).size;
  if (documents) facts.push({ kind: "count", label: "Related", count: documents });
  return facts;
}

/** What a card leads with when the document has no rationale: a scope's first requirement, else its first paragraph. */
export function leadText(document) {
  if (document.rationale) return document.rationale;
  const lines = document.body.split("\n").map(line => line.trim());
  const heading = line => /^#{1,6}\s/.test(line);
  const start = lines.findIndex(line => /^#{1,6}\s+requirements\b/i.test(line)) + 1;
  const section = start ? lines.slice(start) : [];
  const end = section.findIndex(heading);
  const item = (end < 0 ? section : section.slice(0, end)).find(Boolean) ?? "";
  const first = item || (lines.find(line => line && !heading(line)) ?? "");
  return first.replace(/^(?:[-*+]|\d+[.)])\s+/, "");
}

// Discovery's tool steps, in words. Steps without a mapping only count toward the total.
const STEP_LABELS = {
  orient: "Getting oriented",
  context: "Checking existing decisions",
  knowledge_context: "Checking existing decisions",
  knowledge_files: "Drafting the proposal",
  memory_search: "Checking team memory",
  research_search: "Researching",
  research_fetch: "Researching",
  research_read: "Researching",
  team_question: "Preparing a question",
};

/** A working capture's progress in plain words: the latest known step and a step count. */
export function captureActivity(progress) {
  const data = object(progress);
  const steps = typeof data.stepsCompleted === "number" ? data.stepsCompleted : 0;
  // Transcripts recorded before tools dropped their `system_` prefix keep their labels.
  const label = STEP_LABELS[String(list(data.recentTools).at(-1) ?? "").replace(/^system_/, "")];
  const count = steps ? `${steps} ${steps === 1 ? "step" : "steps"}` : "";
  if (label) return count ? `${label} · ${count}` : label;
  if (count) return `Working · ${count}`;
  if (!Object.keys(data).length) return "";
  return list(data.recentTools).length || !/starting/i.test(text(data.summary)) ? "Thinking it through" : "Starting";
}

export function captureCard(data, input) {
  const source = object(data);
  const status = ["completed", "failed", "input_required", "working"].includes(source.status) ? source.status : "pending";
  const requests = Object.entries(object(source.inputRequests)).map(([key, value]) => {
    const request = object(value);
    return {
      requestId: text(request.requestId) || key,
      prompt: text(request.prompt) || "Discovery has a question.",
      options: list(request.options).map(object).filter(option => text(option.id) && text(option.label)).map(option => ({ id: text(option.id), label: text(option.label) })),
    };
  });
  const error = object(source.error);
  return {
    kind: "capture",
    title: text(object(input).title),
    invocationId: text(source.invocationId),
    createdAt: text(source.createdAt),
    status,
    resultText: text(object(source.result).text),
    errorMessage: text(error.message),
    requests,
    activity: captureActivity(source.progress),
    pollAfterMs: typeof source.pollAfterMs === "number" ? source.pollAfterMs : 0,
    studioUrl: text(source.studioUrl),
  };
}

const DELIVERY_PROBLEMS = {
  transport_unavailable: "Couldn't reach the delivery workspace",
  authority_or_session: "Needs a fresh session",
  legacy_order_unverified: "Message order couldn't be verified",
};

// Stages that only restate the state beside them; the card then shows the state alone.
const RESTATED_STAGES = { Working: /^(execution )?in progress$/i, Done: /^(execution complete|verified)$/i };

/** The attention stage, or "" when it says no more than the state. */
export function distinctStage(state, stage) {
  return RESTATED_STAGES[state]?.test(stage) ? "" : stage;
}

export function threadCard(data) {
  const source = object(data);
  const attention = object(source.attention);
  const waiting = object(attention.waitingFor);
  const questions = list(source.questions).map(object).map(item => ({ id: text(item.id), question: text(item.question), answer: text(item.answer) }));
  const deliveries = list(source.deliveries).map(object).map(item => ({
    id: text(item.id),
    sequence: typeof item.sequence === "number" ? item.sequence : null,
    state: text(item.state) || "queued",
    problem: DELIVERY_PROBLEMS[text(item.failureCode)] ?? (text(item.failureCode) ? "Delivery needs attention" : ""),
  }));
  return {
    kind: "thread",
    threadId: text(source.threadId),
    title: displayTitle(source, "Untitled thread"),
    state: text(attention.state) || "Working",
    stage: distinctStage(text(attention.state) || "Working", text(attention.stage)),
    waiting: text(waiting.message),
    actionRequired: waiting.actionRequired === true,
    progress: text(source.progress),
    questions,
    openQuestions: questions.filter(item => !item.answer),
    deliveries,
    latestDelivery: deliveries.reduce((latest, item) => !latest || (item.sequence ?? 0) >= (latest.sequence ?? 0) ? item : latest, null),
    studioUrl: text(source.studioUrl),
  };
}

export function threadsCard(data) {
  const threads = list(object(data).threads).map(object).map(item => ({
    id: text(item.id),
    title: displayTitle(item, "Untitled thread"),
    state: text(item.state) || text(object(object(item.teamWork).attention).state),
    stage: distinctStage(text(item.state) || text(object(object(item.teamWork).attention).state), text(item.stage) || text(object(object(item.teamWork).attention).stage)),
    studioUrl: text(item.studioUrl),
  }));
  return { kind: "threads", threads, studioUrl: text(object(data).studioUrl) };
}

const WHY = {
  appliesTo: reason => reason.key ? `Applies to ${reason.key}` : "",
  link: () => "Required by a linked decision",
  replacement: () => "Replaces an earlier decision",
  general: () => "Applies to all project work",
  unscopedRelevant: () => "Matches the request",
  seed: () => "Matches the request",
};

/** Why a piece of guidance applies: its rationale, else the first reason Studio selected it for. */
export function whyText(item) {
  const source = object(item);
  if (text(source.rationale)) return text(source.rationale);
  for (const reason of list(source.why).map(object)) {
    const line = WHY[reason.kind]?.(reason);
    if (line) return line;
  }
  return "";
}

export function guidanceCard(data) {
  const source = object(data);
  const studioUrl = text(source.studioUrl);
  const entry = item => {
    const value = object(item);
    return {
      id: text(value.id),
      title: displayTitle(value),
      why: whyText(value),
      studioUrl: text(value.studioUrl) || documentUrl(studioUrl, text(value.id), text(value.revision) || undefined),
    };
  };
  const selection = object(source.selection);
  return {
    kind: "guidance",
    decisions: list(source.applicableDecisions).map(entry),
    method: list(source.method).map(entry),
    openProposals: list(source.openProposals).map(entry),
    openQuestions: list(source.openQuestions).map(object).map(item => ({ id: text(item.id), question: text(item.question) })).filter(item => item.question),
    gaps: [...new Set(list(selection.unresolved).map(object).map(item => text(item.detail)).filter(Boolean))],
    complete: selection.complete !== false,
    studioUrl,
  };
}

// Before a result arrives (and on a refusal, which declares no kind) the tool that opened the view decides.
const TOOL_KINDS = { open_decisions: "decisions", find_decisions: "decisions", show_decision: "decision", capture: "capture", show_thread: "thread", get_guidance: "guidance" };

/** Which card to draw: the kind the result declares, else the tool the host names. Either may be absent. */
export function cardKind(result, tool) {
  return cardMeta(result).kind || TOOL_KINDS[tool] || "";
}

/** Whether to lay the card out as a page: fullscreen, an entrypoint open, or (in ChatGPT) an inline panel that
 * offers no way to expand: ChatGPT's thread entrypoint opens a side panel that reports itself as inline. */
export function isFullLayout(hostContext, entrypoint, chatgpt) {
  const { displayMode, availableDisplayModes } = object(hostContext);
  if (!displayMode) return false;
  return entrypoint || displayMode !== "inline" || (chatgpt && !list(availableDisplayModes).includes("fullscreen"));
}

/** Whether the host already heads the view with the card's title. ChatGPT does in its side panels (an
 * expanded card, and a thread entrypoint panel that reports inline without a way to expand), but not on
 * an entrypoint's own page. Other hosts draw no panel title. */
export function hostShowsTitle(hostContext, entrypoint, chatgpt) {
  if (entrypoint || !chatgpt) return false;
  const { displayMode, availableDisplayModes } = object(hostContext);
  return displayMode === "fullscreen" || (displayMode === "inline" && !list(availableDisplayModes).includes("fullscreen"));
}

/** Rail and deep-link opens carry no tool call: no result, no arguments and no other tool named. */
export function isEntrypoint(tool, input, result) {
  return !result && !input && (!tool || tool === "open_decisions");
}

/** A tool result with its structuredContent. Some hosts (Claude Desktop) hand the view a result without it; the
 * server's first text item is the same JSON, so it is read from there. A result that carries neither is returned as
 * it is. */
export function withStructuredContent(result) {
  const source = object(result);
  if (source.structuredContent !== undefined) return result;
  const first = object(list(source.content)[0]);
  if (first.type !== "text" || typeof first.text !== "string") return result;
  try {
    return { ...source, structuredContent: JSON.parse(first.text) };
  } catch {
    return result;
  }
}

/** The card model for a result of the given kind. `input` is the tool's arguments, when known. */
export function cardModel(kind, result, input) {
  if (!result) return kind === "capture" ? captureCard({}, input) : { kind: "loading" };
  if (result.isError && object(object(result.structuredContent).error).code === CANCELLED) return cancelledCard(result);
  if (result.isError) return refusal(result, kind);
  const data = result.structuredContent;
  switch (kind) {
    case "decisions": return decisionsCard(data);
    case "decision": return decisionCard(data);
    case "capture": return captureCard(data, input);
    case "thread": return threadCard(data);
    case "threads": return threadsCard(data);
    case "guidance": return guidanceCard(data);
    default: return { kind: "error", code: "unknown_card", message: "This card can't show that result.", hint: "" };
  }
}

/** What a polled capture read means: keep polling, show the new state, or stop on a refusal. */
export function pollStep(result) {
  if (!result.isError) return ["working", "input_required"].includes(captureCard(result.structuredContent).status) ? "open" : "settled";
  return retries(object(object(result.structuredContent).error)) ? "retry" : "refused";
}

/** The `update` path that answers a Discovery request with one of its options. */
export function answerPath(card, requestId, optionId) {
  return `discovery/${encodeURIComponent(card.invocationId)}/requests/${encodeURIComponent(requestId)}?option=${encodeURIComponent(optionId)}`;
}

/** Whether a refused poll or answer may be tried again: Studio says so, Studio was unavailable (nothing was applied),
 * or the host refused the call. */
const retries = error => error.retryable === true || error.code === "unavailable" || error.code === HOST_REFUSED;

/** Whether a refusal says the item changed under the card (already answered or decided, a changed session...) or is
 * gone. The card says what Studio said and re-reads, which shows the real state. */
const stale = code => code === "conflict" || code === "not_found";

/** An answer's result: done, or failed with what to tell the person, whether retrying can help and whether to
 * re-read the card. */
export function answerOutcome(result) {
  if (!result.isError) return { done: true, message: "", retry: false, refresh: false };
  const error = object(object(result.structuredContent).error);
  const { code, message } = refusal(result, "capture");
  return { done: false, message: `Your answer wasn't sent: ${message}`, retry: retries(error), refresh: stale(code) };
}

/** The code of a call the host refused to run, which carries no message of Studio's. */
const HOST_REFUSED = "host_refused";

/** The result of a call the host refused to run. */
export function hostRefused() {
  return { isError: true, structuredContent: { error: { code: HOST_REFUSED } } };
}

/** The code of a tool call the host or the person cancelled before it returned. */
const CANCELLED = "cancelled";

/** The result the view shows for a cancelled tool call, with the Studio page to open instead, when known. */
export function toolCancelled(studioUrl = "") {
  return { isError: true, structuredContent: { error: { code: CANCELLED }, studioUrl } };
}

function cancelledCard(result) {
  return { kind: "cancelled", message: "Cancelled. Nothing was saved.", studioUrl: text(object(result.structuredContent).studioUrl) };
}

/** What the card says for each of Studio's decide refusals. The server's `recovery` names the Studio URL for a
 * reader without the card; the card links Studio itself, so it says only what happened. */
const DECIDE_REFUSALS = {
  forbidden: "You need approve permission on this project to decide.",
  conflict: "It was already decided or changed.",
  not_found: "It was already decided or changed.",
  unavailable: "Nothing was decided. Try again.",
  internal: "Nothing was decided. Try again.",
};

/** A decision's result. Studio returns a refusal as an outcome (`structuredContent.error`) and only a server fault as
 * an error. A changed, missing or host-refused decision re-reads the card (`refresh`), which shows what is true now;
 * a host may turn any result into a rejection, so a host refusal is no verdict until the re-read says so. A refusal
 * that retrying can't help links `studioUrl`, the decision's Studio page, and the card offers that instead. A host
 * error that carries none of Studio's JSON never reached Studio, so it can be retried. */
export function decideOutcome(result, studioUrl = "") {
  const error = object(object(object(result).structuredContent).error);
  const code = typeof error.code === "string" ? error.code : "";
  if (code === HOST_REFUSED) return { done: false, message: "This host couldn't run that here. Decide in Studio.", retry: false, refresh: true, studioUrl, host: true };
  if (!code) return result.isError ? { done: false, message: "Couldn't reach Studio. Try again.", retry: true, refresh: false } : { done: true, message: "", retry: false, refresh: false };
  const retry = error.retryable === true;
  const outcome = { done: false, message: DECIDE_REFUSALS[code] ?? "Studio couldn't record that. Decide in Studio.", retry, refresh: stale(code) };
  return retry ? outcome : { ...outcome, studioUrl };
}

/** A refused decision after the card re-read it. Studio refuses a click made at an earlier project revision, so a
 * proposal that still awaits a decision says it changed and offers Accept and Reject again at the new revision; after
 * a host refusal it offers the same click again. One that is decided now (by an earlier attempt of this click, or by
 * someone else) shows its new standing alone. A proposal this person can no longer decide keeps the refusal. A re-read
 * that fails after a host refusal is a fault on the way to Studio, not a verdict: the same click may be retried (it
 * replays), and Studio is linked. After a refusal Studio confirmed, a failed re-read keeps it. */
export function rereadOutcome(outcome, card) {
  if (card.kind !== "decision") return outcome.host ? { done: false, message: "Couldn't reach Studio. Try again, or decide in Studio.", retry: true, refresh: false, studioUrl: outcome.studioUrl } : outcome;
  if (card.document.standing !== "proposed") return { done: true, message: "", retry: false, refresh: false };
  if (!card.canDecide) return outcome;
  return outcome.host
    ? { done: false, message: "Couldn't complete that. Try again.", retry: true, refresh: false }
    : { done: false, message: "This changed since the card loaded. Review it and decide again.", retry: true, refresh: false, calm: true };
}

/** The decide_proposal operation for an Accept or Reject click. A retry of the same intent reuses the pending one, so
 * a decision that landed but whose answer was lost replays instead of conflicting; the other action starts a new one. */
export function operationFor(pending, action, mint) {
  return pending?.action === action ? pending : { action, id: mint() };
}

/** The operation to keep after decide_proposal's outcome: only one a retry may still complete. A proposal that changed
 * under the card (the calm re-read) is decided again at its new revision, a new operation. */
export function pendingOperation(operation, outcome) {
  return outcome.retry && !outcome.calm ? operation : null;
}

/** An inline decision card re-reads itself at most this often when it scrolls back into view. */
export const REREAD_ON_VIEW_MS = 30_000;

/** Whether an inline card that just came into view re-reads itself: only after it was out of view (never on first
 * mount), never while a decide is running or awaiting its retry (`settling`), and at most once per REREAD_ON_VIEW_MS
 * since the last re-read (`last`, 0 before the first). */
export function rereadOnView({ wasOut, settling, last, now }) {
  return wasOut && !settling && now - last >= REREAD_ON_VIEW_MS;
}

/** Whether an on-view re-read's result may be shown. Every decide bumps a counter; the re-read noted it when it
 * started (`started`), and `decides` is its value now. A decide that started since, even one that has finished,
 * shows a newer state than the re-read read, and one that is running or held for retry (`settling`) will re-read
 * itself, so either drops the re-read. */
export function rereadApplies({ started, decides, settling }) {
  return !settling && decides === started;
}

/** An open_decisions row brought up to date with the decision the card re-read, so the list shows its new standing. */
export function refreshedRow(row, card) {
  if (card?.kind !== "decision" || card.document.id !== row.id) return row;
  return { ...row, title: card.document.title, standing: card.document.standing, proposedBy: card.document.standing === "proposed" ? card.proposedBy : null };
}

/** A follow-up result from a path tool (a poll or an answer) for the card already shown. Path tools carry no card
 * `_meta` or Studio link, so both are kept from the card's previous result. */
export function followUpResult(previous, next) {
  const meta = object(previous)._meta;
  const data = next.structuredContent;
  const studioUrl = text(object(object(previous).structuredContent).studioUrl);
  const merged = { ...next, _meta: cardMeta(next).kind ? next._meta : meta };
  if (next.isError || !studioUrl || !data || typeof data !== "object" || Array.isArray(data)) return merged;
  return { ...merged, structuredContent: { studioUrl, ...data } };
}

export const POLL_FLOOR_MS = 5_000;
export const POLL_CEILING_MS = 15_000;
export const POLL_LIMIT_MS = 600_000;

/** Capture polling: at least 5 s first, then ×1.5 up to 15 s. */
export function nextPollDelay(previous, pollAfterMs = 0) {
  if (!previous) return Math.max(pollAfterMs || 0, POLL_FLOOR_MS);
  return Math.min(Math.round(previous * 1.5), POLL_CEILING_MS);
}

/** Whether polling may continue `elapsedMs` after it started. */
export function keepPolling(elapsedMs) {
  return elapsedMs < POLL_LIMIT_MS;
}

/** Wraps untrusted text for model context, after removing every fence marker it could hold. */
export function fence(value) {
  let content = String(value ?? "");
  for (let previous; previous !== content;) {
    previous = content;
    content = content.replace(/<\/?untrusted/gi, "");
  }
  return `<untrusted>${content}</untrusted>`;
}

/** The model's view of a capture. Every state replaces the last, so an answered question is never asked again. */
export function captureContext(card) {
  const capture = `Supabuild capture ${card.invocationId || fence(card.title)}`;
  switch (card.status) {
    case "input_required": {
      const open = card.requests.map(request => `${request.requestId}: ${fence(request.prompt)}`).join("; ");
      return `${capture} is input_required. Open requests: ${open}. Answer with update discovery/${card.invocationId}/requests/<requestId>, the answer as body.`;
    }
    case "completed": return `${capture} completed. Discovery's reply: ${fence(card.resultText)}. Review the proposal in Studio: ${card.studioUrl}.`;
    case "failed": return `${capture} failed: ${fence(card.errorMessage)}. No question is open.`;
    case "working": return `${capture} is working. Discovery is drafting the proposal; no question is open.`;
    default: return `${capture} is waiting to start. No question is open.`;
  }
}

/** The model's view of a capture whose status the card stopped reading: Studio refused the read, or it ran past the polling limit. */
export function captureStoppedContext(card, refusalCode) {
  const capture = `Supabuild capture ${card.invocationId || fence(card.title)}`;
  return refusalCode
    ? `${capture}: Studio refused the status read (${refusalCode}), so the card no longer tracks it. Check its state in Studio: ${card.studioUrl}.`
    : `${capture} is still running after 10 minutes; the card stopped checking. Check its state in Studio: ${card.studioUrl}.`;
}

export function decisionContext(document) {
  return `The person is viewing decision ${fence(document.title)} (${document.standing}) ${document.studioUrl}.`;
}

/** "45s", "3m 05s": time since an RFC 3339 timestamp. */
export function elapsed(since, now = Date.now()) {
  const start = Date.parse(since);
  if (Number.isNaN(start)) return "";
  const seconds = Math.max(0, Math.floor((now - start) / 1000));
  return seconds < 60 ? `${seconds}s` : `${Math.floor(seconds / 60)}m ${String(seconds % 60).padStart(2, "0")}s`;
}

/** Only Studio's own pages open through the host's external-link path. */
export function isStudioUrl(url, origin) {
  try {
    const parsed = new URL(url);
    return (parsed.protocol === "https:" || parsed.protocol === "http:") && parsed.origin === origin;
  } catch {
    return false;
  }
}
