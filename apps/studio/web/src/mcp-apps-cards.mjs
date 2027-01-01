// MCP Apps card models: each card tool's structuredContent, shaped for the view in src/mcp-apps.
// The server declares each result's kind and title in `_meta["supabuild/card"]` and sorts its lists.
import { checkGuidance, wording } from "./verdict-intent.mjs";
import { FROM_A_CARD, knowledgeHash, knowledgeRoute, standingLabel } from "./knowledge.mjs";
import { settingsParts, splitFrontmatter } from "./markdown.mjs";
import { displayTitle } from "./display-title.mjs";
import { shortDate } from "./reader-dates.mjs";
import { changeLabel, changeLabels } from "./change-labels.mjs";
import { repositoryLabel } from "./repository-label.mjs";
import { walkthroughImage } from "./walkthrough-line.mjs";
import surfaceWords from "./surface-words.mjs";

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

/** The slug of the project a card's result is from, when its call named one; empty for the home project. The widget
 * `_meta` says it, and the structured content for a host that drops `_meta`. */
export function cardProject(result) {
  const meta = object(object(object(object(result)._meta)["supabuild/card"]).project);
  const data = object(object(object(result).structuredContent).project);
  return text(meta.slug) || text(data.slug);
}

const PATH_TOOLS = new Set(["create", "read", "update", "delete", "search", "message"]);

/** A follow-up call's arguments in the card's project: a card tool or card action takes `project`, a path tool takes
 * the `projects/<project>/` prefix. A call that already names a project, or a card in the home project, is unchanged. */
export function inProject(name, args, project) {
  if (!project) return args;
  if (!PATH_TOOLS.has(name)) return "project" in args ? args : { ...args, project };
  if (typeof args.path !== "string") return args;
  const path = args.path.replace(/^\/+/, "");
  if (path === "projects" || path.startsWith("projects/") || path.startsWith("projects?")) return args;
  return { ...args, path: `projects/${encodeURIComponent(project)}/${path}` };
}

const NOT_FOUND = {
  decision: "This decision isn't in this project, or you can't see it.",
  thread: "This thread isn't in this project, or you can't see it.",
  message: "This message isn't in this project, or you can't see it.",
  question: "This question isn't in this project, or you can't see it.",
  incident: "This incident isn't in this project, or you can't see it.",
};

export function refusal(result, kind) {
  const error = object(object(object(result).structuredContent).error);
  const code = typeof error.code === "string" ? error.code : "refused";
  const message = (code === "not_found" && NOT_FOUND[kind]) || (code === "invalid_input" && "This request couldn't be read. Ask again in other words.");
  if (message) return { kind: "error", code, message, hint: "" };
  return {
    kind: "error",
    code,
    message: (code === HOST_REFUSED && "This host couldn't run that.") || text(error.message) || "Hamster could not complete this request.",
    hint: code === "unavailable" || code === HOST_REFUSED ? "Try again in a moment." : "",
  };
}

/** A document's Studio URL, built from another URL in the same project. It opens the current version. */
export function documentUrl(studioUrl, id) {
  if (!studioUrl) return "";
  try {
    const url = new URL(studioUrl);
    const { project } = knowledgeRoute(url.hash);
    if (!project) return "";
    return `${url.origin}/#${knowledgeHash({ project, doc: id })}`;
  } catch {
    return "";
  }
}

/** "scope" → "Scope". */
const capitalize = value => value.replace(/^./, letter => letter.toUpperCase());

/** A knowledge type people can read beside a decision ("Intent"), or "" for a decision or an untyped document.
 * open_decisions also lists captured intents, so rows and the decision card name any other type. */
export function typeLabel(type) {
  return /^decision$/i.test(text(type)) ? "" : capitalize(text(type));
}

/** Inline Markdown as the plain text Studio's renderer shows for it: code spans, emphasis and links lose their marks
 * (`events` → events, **x** → x, [label](url) → label). The card shows a rationale as one line of text, not Markdown. */
export function inlineText(value) {
  return text(value)
    .replace(/`([^`]+)`/g, "$1")
    .replace(/\[([^\]]+)\]\([^)]*\)/g, "$1")
    .replace(/(\*\*|__)(?=\S)(.+?)(?<=\S)\1/g, "$2")
    .replace(/(^|[^\w*])([*_])(?=\S)(.+?)(?<=\S)\2(?![\w*])/g, "$1$3");
}

/** Who published a proposal's current content: a name and a time, never an actor id; null when the server can't tell. */
function person(value) {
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
    snippet: inlineText((text(data.rationale) || text(data.snippet)).split("\n")[0].trim()),
    proposedBy: person(data.proposedBy),
    waitingOnYou: data.waitingOnYou === true,
    project: text(object(data.project).slug),
    projectName: text(object(data.project).name),
    studioUrl: text(data.studioUrl),
  };
}

/** A list row's line under its title (`text`), what a screen reader says for it (`name`), and the person it names
 * (`person`, for their avatar). A proposal the person can decide here (`canDecide`, the list's) needs their decision;
 * one they can't names its proposer and date; any other row, and a proposal whose proposer is unknown (a search hit,
 * or one published before the history Studio reads), says its type and why it holds. */
export function rowMeta(row, canDecide, locale = undefined, now = new Date()) {
  const by = row.proposedBy;
  if (row.standing === "proposed" && canDecide) {
    return by
      ? { text: `${CARD_WORDS.awaitingYourDecision} ·\u00a0${by.actor}`, name: CARD_WORDS.awaitingYourDecisionBy(by.actor), person: null }
      : { text: CARD_WORDS.awaitingYourDecision, name: CARD_WORDS.awaitingYourDecision, person: null };
  }
  if (row.standing === "proposed" && by) {
    const date = shortDate(by.at, locale, now);
    return { text: [by.actor, date].filter(Boolean).join(" ·\u00a0"), name: CARD_WORDS.personName(CARD_WORDS.standsBehind.proposed, by.actor, date), person: by };
  }
  const why = [row.typeLabel, row.snippet].filter(Boolean).join(" · ");
  return { text: why, name: why, person: null };
}

/** Decisions in the server's order: open_decisions, or find_decisions when the result names its query (a host that
 * kept the tool list from before find_decisions stopped drawing a card). `total` counts open_decisions' rows before the
 * server's limit. */
export function decisionsCard(data) {
  const source = object(data);
  const decisions = list(source.decisions ?? source.documents).map(decisionRow);
  return {
    kind: "decisions",
    mode: typeof source.query === "string" ? "find" : "open",
    query: text(source.query),
    decisions,
    projectName: text(object(source.project).name),
    refreshPath: `${text(object(source.project).path)}decisions/documents`,
    nextPath: text(object(object(source.nextRead).arguments).path),
    waitingComplete: source.waitingComplete === true,
    waitingTotal: typeof source.waitingTotal === "number" ? source.waitingTotal : null,
    total: typeof source.total === "number" ? source.total : decisions.length,
    canDecide: source.canDecide === true,
    studioUrl: text(source.studioUrl),
  };
}

export function decisionPage(result) {
  const data = object(result.structuredContent);
  const next = object(data.nextRead);
  const valid = Array.isArray(data.documents) && Number.isInteger(data.total)
    && Number.isInteger(data.waitingTotal) && typeof data.waitingComplete === "boolean"
    && (data.nextRead == null || (next.tool === "read" && text(object(next.arguments).path)));
  return cardModel("decisions", result.isError || valid ? result : hostRefused());
}

// Typed relations in the order a card shows them (what superseded or is superseded first, then what binds, then
// mentions), each in its two directions: as this document's link, and as another document's link back to it.
const RELATION_LABELS = {
  supersedes: { outgoing: "Supersedes", backlink: "Superseded by" },
  constrained_by: { outgoing: "Constrained by", backlink: "Constrains" },
  depends_on: { outgoing: "Depends on", backlink: "Needed by" },
  references: { outgoing: "References", backlink: "Referenced by" },
};
const RELATION_ORDER = Object.keys(RELATION_LABELS);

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
    const label = RELATION_LABELS[rel]?.[direction];
    // A host that cuts the document id still has the title. Dropping the row hides the link.
    if (!label || (!text(target.id) && !text(target.title) && !text(target.path))) return null;
    return {
      rel, direction, label, id: text(target.id), title: displayTitle(target),
      standing: text(target.standing) || "reference", status: text(target.status),
      studioUrl: documentUrl(studioUrl, text(target.id)),
    };
  };
  return {
    kind: "decision",
    project: text(object(source.project).slug),
    document: {
      id: text(doc.id),
      title: displayTitle(doc, "Untitled decision"),
      typeLabel: typeLabel(doc.type),
      standing: text(doc.standing) || "reference",
      rationale: inlineText(doc.rationale),
      appliesTo: list(doc.appliesTo).map(text).filter(Boolean),
      body: body.trim(),
      linkWarning: text(doc.linkWarning),
      status: text(meta.find(([key]) => key === "supabuild.status")?.[1]),
      studioUrl,
    },
    links: [...list(links.outgoing).map(chip("outgoing")), ...list(links.backlinks).map(chip("backlink"))].filter(Boolean)
      .sort((a, b) => RELATION_ORDER.indexOf(a.rel) - RELATION_ORDER.indexOf(b.rel)),
    receipts: list(source.receipts).map(receipt).filter(item => item.action),
    proposedBy: person(source.proposedBy),
    revision: text(source.revision),
    canDecide: source.canDecide === true,
  };
}

/** The decision card's status and refusal words, in one place, so their wording changes in one edit. Pill words come from Studio
 * (`standingLabel`), Activity lines from Studio's `receiptSentence`, and relation labels from RELATION_LABELS. */
export const CARD_WORDS = {
  /** Who stands behind the document: the fact block's label, and the verb a screen reader says before the person. */
  standsBehind: { proposed: "Proposed", accept: surfaceWords.accepted, reject: surfaceWords.rejected, retire: "Archived" },
  /** The person as a screen reader says it, in a list row and in the card's byline: "Proposed by Jordan Kim, Nov 5". */
  personName: (verb, actor, date) => `${verb} by ${actor}${date ? `, ${date}` : ""}`,
  /** Before a rejecting or retiring person's note, for a screen reader. */
  note: "Note: ",
  /** The relation chip's trailing count of the other relations, and how a screen reader says it. */
  more: count => `+${count}`,
  moreName: count => `${count} more ${count === 1 ? "relation" : "relations"}`,
  /** A decisions-list proposal the person can decide. */
  awaitingYourDecision: "Awaiting your decision",
  awaitingYourDecisionBy: actor => `Awaiting your decision, proposed by ${actor}`,
  appliesTo: "Applies to",
  /** The fullscreen list's way back from a decision it opened. */
  allDecisions: "All decisions",
  waitingOnYou: "Waiting on you",
  nothingWaiting: "Nothing waiting on you",
  waitingIncomplete: "Some decisions couldn’t be checked.",
  /** The inline decisions list's Studio link on a host without fullscreen, when it shows only some. */
  openAll: total => `Open all ${total} in Hamster`,
  why: "Why",
  relations: "Links",
  activity: "Activity",
  loading: "Loading…",
  /** Accept and Reject while they run (the button and the screen reader say it), and once they landed. */
  deciding: { accept: "Accepting…", reject: "Rejecting…" },
  decided: { accept: surfaceWords.accepted, reject: surfaceWords.rejected },
  /** A decide refusal that carries no `recovery` of Studio's own. */
  refused: "Hamster couldn’t record that. Decide in Hamster.",
  unreachable: "Couldn’t reach Hamster. Try again.",
  unreachableOrStudio: "Couldn’t reach Hamster. Try again, or decide in Hamster.",
  chatCantRun: "This chat couldn’t run that. Decide in Hamster.",
  nothingDecided: "Nothing was decided. Try again.",
  changed: "This proposal changed. Review it and decide again.",
  /** The message card: the viewer's state as a pill, the recipients' states, and the one action. */
  messageFrom: name => `${name} sent you a message`,
  messageReplyFrom: name => `${name} replied`,
  messageSent: "Your message",
  messageStates: { pending: "Waiting for you", replied: "Replied", acknowledged: "Got it" },
  recipientStates: { pending: "Waiting", replied: "Replied", acknowledged: "Got it" },
  /** An access request its recipient settled by giving the access. */
  accessGiven: "Access given",
  gotIt: "Got it",
  gettingIt: "Sending…",
  reply: "Reply",
  replying: "Sending…",
  replyPlaceholder: "Write a reply…",
  sendReply: "Send",
  replyInChat: "Reply in chat.",
  replies: "Replies",
  recipients: "Sent to",
  notRecorded: "Couldn’t record that: ",
  /** The question card: status, inline reply box, and answer confirmation. */
  questionWaiting: "Needs answer",
  questionAnswered: "Answered",
  answerPlaceholder: "Type your answer…",
  sendAnswer: "Send answer",
  sendingAnswer: "Sending…",
  answerRecorded: "Answer recorded.",
  /** The incident card: severity/status labels, impact section, and actions. */
  openIncident: "Open incident",
  openThread: "Open thread",
  impact: "Impact",
  incidentStatusLabels: { open: "Open", investigating: "Investigating", mitigated: "Mitigated", resolved: "Resolved", closed: "Closed" },
  severityLabels: { critical: "Critical", high: "High", medium: "Medium", low: "Low", info: "Info" },
  /** The source card's connect row; a connected row names the service alone. */
  connect: name => `Connect ${name}`,
  connectAction: "Connect",
  connecting: "Opening…",
  connected: "Connected",
  signInNotStarted: "The sign-in didn’t start: ",
  githubLine: "Install and authorize the Hamster GitHub App to share repositories.",
  githubAccountLine: "Connect your own GitHub account to list the repositories you can push to.",
  subscriptionLine: name => `Sign in with your ${name} subscription so Hamster can build with it.`,
  pasteCode: "Paste the code it shows into this chat.",
  enterCode: code => `Enter ${code} when it asks for a code.`,
};

/** Who stands behind the document, as a person chip: for a proposal who proposed it, else the newest decision on it.
 * A superseded document has none: what superseded it is its attribution. `verb` is the fact block's label and the
 * start of what a screen reader says; `channel` names a decision made on a card in chat. Null when nobody is known. */
export function personChip(card, locale = undefined, now = new Date()) {
  if (replacedBy(card)) return null;
  const proposed = card.document.standing === "proposed";
  const latest = card.receipts[0];
  const who = proposed ? card.proposedBy : latest;
  if (!who) return null;
  const verb = CARD_WORDS.standsBehind[proposed ? "proposed" : latest.action] ?? CARD_WORDS.standsBehind.accept;
  return { verb, actor: who.actor, date: shortDate(who.at, locale, now), channel: !proposed && latest.channel === "mcp-app" ? FROM_A_CARD : "" };
}

/** A decision's pill: what happened to it when its frontmatter says so, else its standing. */
export function decisionLabel(document) {
  return standingLabel(document.standing, document.status);
}

/** What superseded the document, once that holds (the newer one is accepted, or this one says it was superseded):
 * the chip that leads a superseded card. */
export function replacedBy(card) {
  return card.links.find(link => link.rel === "supersedes" && link.direction === "backlink"
    && (link.standing === "accepted" || card.document.status === "superseded")) ?? null;
}

/** The one relation an inline card names, the one that carries the meaning: what superseded it; else what it
 * supersedes; else, for a proposal, what constrains it; else the first in the card's link order. */
export function meaningLink(card) {
  const outgoing = rel => card.links.find(link => link.rel === rel && link.direction === "outgoing");
  return replacedBy(card) ?? outgoing("supersedes") ?? (card.document.standing === "proposed" ? outgoing("constrained_by") : undefined)
    ?? card.links[0] ?? null;
}

/** A rejecting or retiring person's note, which an inline card shows in place of its reason line; "" otherwise. */
export function decisionNote(card) {
  const latest = card.receipts[0];
  return card.document.standing !== "proposed" && !replacedBy(card) && (latest?.action === "reject" || latest?.action === "retire") ? latest.note : "";
}

/** The inline card's chip row: the person chip, and the one relation slot (the relation that carries the meaning,
 * with `more`, how many other relations it folds in). */
export function inlineChips(card, locale = undefined, now = new Date()) {
  const link = meaningLink(card);
  return { person: personChip(card, locale, now), link, more: link ? card.links.length - 1 : 0 };
}

/** The links of each relation and direction (`key`, such as "constrained_by:backlink"), in the card's link order.
 * `label` is for display only. */
export function relationGroups(links) {
  const groups = new Map();
  for (const link of links) {
    const key = `${link.rel}:${link.direction}`;
    if (!groups.has(key)) groups.set(key, { key, label: link.label, links: [] });
    groups.get(key).links.push(link);
  }
  return [...groups.values()];
}

/** Fullscreen's fact block, one labelled row each: what superseded it, or who stands behind it (the person chip), and
 * where it applies. */
export function decisionFacts(card, locale = undefined, now = new Date()) {
  const facts = [];
  const replacement = replacedBy(card);
  const person = personChip(card, locale, now);
  if (replacement) facts.push({ kind: "link", label: replacement.label, link: replacement });
  else if (person) facts.push({ kind: "person", label: person.verb, person });
  if (card.document.appliesTo.length) facts.push({ kind: "tags", label: CARD_WORDS.appliesTo, tags: card.document.appliesTo });
  return facts;
}

// Chief's tool steps, in words. Steps without a mapping only count toward the total.
const STEP_LABELS = {
  orient: "Getting oriented",
  context: "Checking existing decisions",
  knowledge_context: "Checking existing decisions",
  knowledge_files: "Drafting the document",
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
  const status = ["completed", "failed", "cancelled", "input_required", "working"].includes(source.status) ? source.status : "pending";
  const requests = Object.entries(object(source.inputRequests)).map(([key, value]) => {
    const request = object(value);
    return {
      requestId: text(request.requestId) || key,
      prompt: text(request.prompt) || "Chief has a question.",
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
    // A failed turn's typed failure (Studio's `TurnFailure`): the message already says what
    // failed and what to do, so the card adds no step of its own.
    errorTyped: Boolean(text(object(error.failure).code)),
    requests,
    activity: captureActivity(source.progress),
    pollAfterMs: typeof source.pollAfterMs === "number" ? source.pollAfterMs : 0,
    studioUrl: text(source.studioUrl),
    // What a completed or failed turn published (Studio's receipt): a list, empty when it published nothing,
    // or null for a result from before Studio reported it, which says neither.
    proposed: Array.isArray(source.published)
      ? source.published.map(object).filter(item => text(item.documentId))
        .map(item => ({ documentId: text(item.documentId), studioUrl: text(item.studioUrl) }))
      : null,
  };
}

/** The Studio page a capture card opens: the document its turn saved, else the project's Knowledge list. */
export function captureStudioUrl(card) {
  return card.proposed?.[0]?.studioUrl || card.studioUrl;
}

const MESSAGE_STATES = ["pending", "replied", "acknowledged"];
const messageState = value => MESSAGE_STATES.includes(value) ? value : "";

function messagePerson(value) {
  const person = object(value);
  return { memberId: text(person.memberId), name: text(person.name) || "A teammate" };
}

function messageBody(value) {
  const source = object(value);
  return {
    messageId: text(source.messageId),
    from: messagePerson(source.from),
    recipients: list(source.to).map(object).map(item => ({ ...messagePerson(item), state: messageState(item.state) || "pending", respondedAt: text(item.respondedAt), accessGiven: item.accessGiven === true })),
    body: text(source.body),
    replyTo: text(source.replyTo),
    sentAt: text(source.sentAt),
  };
}

/** A direct teammate message (`read messages/<id>`). The viewer is a recipient when `yourState` is present, else the
 * sender. Replies run oldest first. The server's `answerWith` is for the model and is ignored. */
export function messageCard(data) {
  const source = object(data);
  return {
    kind: "message",
    ...messageBody(source),
    yourState: messageState(source.yourState),
    replies: list(source.replies).map(messageBody).sort((a, b) => a.sentAt.localeCompare(b.sentAt)),
  };
}

/** The `update` path that acknowledges a message ("Got it"). The key is fixed per message, so a second click changes nothing. */
export function ackPath(card) {
  const id = encodeURIComponent(card.messageId);
  return `messages/${id}?key=mcp-app:ack-${id}`;
}

/** The `update` path that sends a direct reply to a teammate message. */
export function messageReplyPath(card, operationId) {
  const id = encodeURIComponent(card.messageId);
  return `messages/${id}?key=mcp-app:reply-${encodeURIComponent(operationId)}`;
}

/** An acknowledgement's result: done, or failed with what to tell the person; a changed or missing message re-reads. */
export function ackOutcome(result) {
  if (!result.isError) return { done: true, message: "", retry: false, refresh: false };
  const error = object(object(result.structuredContent).error);
  const { code, message } = refusal(result, "message");
  return { done: false, message: `${CARD_WORDS.notRecorded}${message}`, retry: retries(error), refresh: stale(code) };
}

/** An open thread question or delivery prompt (`show_question`). */
export function questionCard(data) {
  const source = object(data);
  const options = list(source.options).map(item => {
    if (typeof item === "string") {
      const label = text(item);
      return label ? { id: label, label } : null;
    }
    const row = object(item);
    const id = text(row.id) || text(row.label);
    const label = text(row.label) || id;
    return id ? { id, label } : null;
  }).filter(Boolean);
  const projectObj = object(source.project);
  return {
    kind: "question",
    threadId: text(source.threadId),
    threadTitle: text(source.threadTitle) || "Thread",
    threadState: text(source.threadState),
    projectName: text(projectObj.name) || text(projectObj.slug),
    questionId: text(source.questionId),
    question: text(source.question),
    answer: text(source.answer),
    options,
    openCount: typeof source.openCount === "number" ? source.openCount : 0,
    studioUrl: text(source.studioUrl),
  };
}

/** The `update` path that answers a thread question directly from the Question card. */
export function questionAnswerPath(card, operationId) {
  return `threads/${encodeURIComponent(card.threadId)}/questions/${encodeURIComponent(card.questionId)}?key=mcp-app:answer-${encodeURIComponent(operationId)}`;
}

/** A question answer's result: done, or failed with what to tell the person and whether to retry or refresh. */
export function questionAnswerOutcome(result) {
  if (!result.isError) return { done: true, message: "", retry: false, refresh: false };
  const error = object(object(result.structuredContent).error);
  const { code, message } = refusal(result, "question");
  return { done: false, message: `${CARD_WORDS.notRecorded}${message}`, retry: retries(error), refresh: stale(code) };
}

/** A Signals incident (`show_incident`). */
export function incidentCard(data) {
  const source = object(data);
  const severity = text(source.severity).toLowerCase();
  const status = text(source.status).toLowerCase() || "open";
  const severityLabel = CARD_WORDS.severityLabels[severity] || (severity ? capitalize(severity) : "");
  const statusLabel = CARD_WORDS.incidentStatusLabels[status] || capitalize(status);
  return {
    kind: "incident",
    incidentId: text(source.incidentId),
    title: text(source.title) || "Incident",
    severity,
    severityLabel,
    status,
    statusLabel,
    summary: text(source.summary),
    impact: text(source.impact),
    service: text(source.service),
    environment: text(source.environment),
    openedAt: text(source.openedAt),
    threadId: text(source.threadId),
    threadUrl: text(source.threadUrl),
    workState: text(source.workState),
    studioUrl: text(source.studioUrl),
  };
}

// Stages that only restate the state beside them; the card then shows the state alone.
const RESTATED_STAGES = { Working: /^(execution )?in progress$/i, Done: /^(execution complete|verified)$/i };

/** The attention stage, or "" when it says no more than the state. */
export function distinctStage(state, stage) {
  return RESTATED_STAGES[state]?.test(stage) ? "" : stage;
}

// A pull request link as Studio writes it.
const PULL_REQUEST = /^https:\/\/github\.com\/[\w.-]+\/[\w.-]+\/pull\/\d+$/;

const SIDE_LABELS = { before: "Before", after: "After" };
const IMAGE_DATA = /^data:image\/(jpeg|png|webp);base64,[A-Za-z0-9+/=]+$/;

/** A member-scoped link to one rendition of a media item (`/m/<mediaId>/<rendition>/<expires>/<signature>`), only on
 * Studio's own origin. */
function memberLink(value, studioOrigin, rendition) {
  const url = text(value);
  if (!studioOrigin || !isStudioUrl(url, studioOrigin)) return "";
  try {
    const [, linked] = new URL(url).pathname.match(/^\/m\/[0-9a-f-]{36}\/(\w+)\/\d+\/[A-Za-z0-9_-]+$/) ?? [];
    return linked === rendition ? url : "";
  } catch {
    return "";
  }
}

/** A video's member-scoped link to its original, only on Studio's own origin. */
export function memberVideoUrl(value, studioOrigin) {
  return memberLink(value, studioOrigin, "original");
}

/** What a picture draws: its inline data, or once a member preview link of the same item has loaded (`loaded`: the
 * item's `id`, the link's `url` and the preview's and the inline image's natural widths), that preview at the inline
 * image's size, so nothing moves. A link that never loads (expired, access gone, or a host that blocks it) leaves the
 * inline data. */
export function pictureSource(image, loaded) {
  if (!loaded?.url || loaded.id !== image.id || !loaded.preview || !loaded.inline) return { src: image.src };
  return { srcSet: `${loaded.url} ${loaded.preview / loaded.inline}x` };
}

/** The preview link a picture still has to load: its link until the item's preview has loaded once, then none. A
 * polling card hands out a new link on every read; the loaded preview stays and is not fetched again. */
export function previewToLoad(image, loaded) {
  return loaded?.id === image.id ? "" : image.preview;
}

/** In order, a Before and an After with the same pair key are one row, Before first (a walkthrough's Before directly
 * followed by its After pairs without a key); every other item is a row of its own. */
export function mediaRows(items) {
  const rows = [];
  const used = new Set();
  items.forEach((item, at) => {
    if (used.has(at)) return;
    const next = items[at + 1];
    const partner = item.pair && item.side
      ? items.findIndex((other, index) => !used.has(index) && index !== at && other.pair === item.pair && other.side && other.side !== item.side)
      : item.side === "Before" && next?.side === "After" && !next.pair ? at + 1 : -1;
    used.add(at);
    if (partner < 0) {
      rows.push([item.image]);
      return;
    }
    used.add(partner);
    const pair = [item, items[partner]].sort((a, b) => (a.side === "Before" ? 0 : 1) - (b.side === "Before" ? 0 : 1));
    rows.push(pair.map(entry => entry.image));
  });
  return rows;
}

/** The widget-only media Studio puts beside a thread's card (`_meta["supabuild/media"]`): rows in Studio's order, a
 * Before / After pair side by side, each named by its caption. An image (or a video's poster) is drawn from inline data
 * first, then from its member-scoped preview link on Studio's origin once that loads (`pictureSource`); a video plays
 * from its member-scoped link there. `changes` names the changes an item is evidence on, each with the head it was
 * taken at. */
export function mediaFromMeta(meta, studioOrigin = "") {
  const items = list(object(meta)["supabuild/media"]).map(object)
    // Studio sends each caption as shown ("Before · …"), so `side` only pairs the items.
    .map((item, index) => {
      const src = IMAGE_DATA.test(text(item.src)) ? text(item.src) : "";
      const video = text(item.kind) === "video" ? memberVideoUrl(item.video, studioOrigin) : "";
      if (!src && !video) return null;
      const shown = walkthroughImage(index, item.caption, undefined, src);
      if (!shown) return null;
      const changes = list(item.changes).map(object).map(change => ({ changeId: text(change.changeId), headSha: text(change.headSha) }))
        .filter(change => change.changeId);
      const preview = src ? memberLink(item.preview, studioOrigin, "preview") : "";
      return { side: SIDE_LABELS[text(item.side)], pair: text(item.pair), image: { ...shown.image, id: text(item.id), preview, video, changes } };
    })
    .filter(Boolean);
  return { rows: mediaRows(items), images: items.map(item => item.image) };
}

const CHANGE_STATES = new Set(Object.keys(changeLabels));
const count = value => typeof value === "number" && Number.isFinite(value) && value >= 0 ? value : 0;

/** The server orders obligations and supplies the available actions. Actions open a
 * confirmation in Studio. Nothing in a contract can supply a tool or an action URL. */
function verdictPanel(data, studioOrigin) {
  const status = object(data.verdict);
  const words = THREAD_WORDS.verdict;
  const state = text(status.verdict);
  const labels = words.states;
  if (!Object.hasOwn(labels, state)) return null;
  const url = value => studioOrigin && isStudioUrl(text(value), studioOrigin) ? text(value) : "";
  const change = url(data.studioUrl);
  const evidence = change && `${change}?tab=evidence`;
  const actions = list(status.actions);
  const rows = list(status.obligations).map(object)
    .filter(row => text(row.id) && text(row.name) && typeof row.status === "string" && Object.hasOwn(words.obligation, row.status))
    .map(row => {
      const source = object(row.source);
      const id = text(row.id);
      const evidenceUrl = url(row.evidence_url);
      return {
        id, name: text(row.name), state: row.status, label: words.obligation[row.status],
        value: text(row.value), claim: text(row.claim), evidenceUrl,
        requestUrl: evidence && row.status === "passed" && actions.includes(`request_evidence:${id}`)
          ? `${evidence}&obligation=${encodeURIComponent(id)}&action=request_evidence` : "",
        source: text(source.title) && typeof source.kind === "string" && Object.hasOwn(words.source, source.kind)
          ? { label: words.source[source.kind], title: text(source.title), url: url(source.url) } : null,
      };
    });
  const run = object(status.run);
  const merge = object(status.merge);
  const mode = object(status.mode).setting;
  const fixing = count(merge.fixes_running);
  const fixingNow = state === "failed" && status.next === "chief_sent_back";
  let summary = text(status.summary);
  if (state === "out_of_date" && text(run.commit) && text(run.current_commit) && run.commit !== run.current_commit) {
    summary = words.stale(run.commit.slice(0, 7), run.current_commit.slice(0, 7));
  } else if (fixingNow && fixing) {
    summary = mode === "enforce" ? words.sentBack(fixing) : words.fixing(fixing);
    if (merge.on_merge === "chief_stops_fixes_and_opens_follow_up_thread") summary += " " + words.followUp;
  }
  if (["passed", "failed", "needs_evidence", "merged_with_failures"].includes(state)
      && text(data.headSha) && text(data.baseSha) && run.commit === data.headSha
      && run.current_commit === data.headSha && !run.out_of_date && !object(status.contract).historical) {
    for (const report of list(status.behavior).map(object)) {
      const [before, after] = list(report.subjects);
      if (before !== data.baseSha || after !== data.headSha || report.changed !== list(report.differences).length
          || !Array.isArray(report.unresolved) || report.compared !== report.changed + report.unchanged) continue;
      const example = report.changed === 1 && report.differences[0];
      const result = example && example.before && example.after ? wording([example]) : null;
      const detail = result?.resource && result.summary.length < 180 ? result.summary : "";
      const changed = report.compared ? `${report.changed} of ${report.compared} examples changed.` : "";
      const missing = report.unresolved.length ? `${report.unresolved.length} unresolved.` : "";
      summary = [summary, detail, changed, missing, report.limit_reached && "Some inputs were not tested."].filter(Boolean).join(" ");
    }
  }
  const guidance = checkGuidance(data, !!evidence && actions.includes("try_again"));
  if (guidance) summary = [summary, guidance].filter(Boolean).join(" ");
  if (mode === "enforce" && merge.allowed === false) summary = [summary, words.waits, text(status.next_step)].filter(Boolean).join(" ");
  return {
    state, label: fixingNow ? words.inProgress : labels[state],
    tone: state === "passed" ? "done" : fixingNow || ["not_run", "running", "out_of_date"].includes(state) ? "waiting" : "attention",
    summary, rows, evidence, locked: object(status.contract).locked === true,
    reviewInStudio: merge.allowed === false || fixing > 0,
    mode: mode === "enforce" ? words.enforce : mode === "report_only" ? words.report : "",
    retryUrl: evidence && actions.includes("try_again") ? `${evidence}&action=refresh` : "",
    reviseUrl: evidence && actions.includes("revise_contract") ? `${evidence}&action=revise_contract` : "",
    followUpUrl: url(object(merge.follow_up_thread).url),
    settingsNote: text(status.settings_note), settingsUrl: url(object(status.mode).settings_url),
  };
}

/** The thread's Source change (`sourceChange`) as the card shows it, or null. Its Studio link must be Studio's own. */
export function sourceChange(value, studioOrigin) {
  const data = object(value);
  const state = text(data.state);
  if (!text(data.id) || !CHANGE_STATES.has(state)) return null;
  const access = object(data.access);
  const files = list(data.files).map(object).filter(file => text(file.path))
    .map(file => ({ path: text(file.path), additions: count(file.additions), deletions: count(file.deletions) }));
  const studioUrl = text(data.studioUrl);
  return {
    id: text(data.id),
    provider: text(data.provider),
    state,
    label: changeLabel({ state, checksWait: object(data.checksWait) }),
    title: text(data.title),
    canReview: data.canReview === true,
    canApprove: data.canApprove === true,
    access: { review: access.review === true, approve: access.approve === true },
    repository: text(data.repository),
    branch: text(data.branch),
    baseBranch: text(data.baseBranch),
    headSha: text(data.headSha),
    baseSha: text(data.baseSha),
    mergeSha: text(data.mergeSha),
    blockers: list(data.blockers).map(text).filter(Boolean),
    files,
    fileCount: Math.max(count(data.fileCount), files.length),
    additions: count(data.additions),
    deletions: count(data.deletions),
    project: text(data.project),
    studioUrl: studioOrigin && isStudioUrl(studioUrl, studioOrigin) ? studioUrl : "",
    verdict: verdictPanel(data, studioOrigin),
  };
}

/** The thread's changes as rows: each named by its own title, else its branch, else its repository; the repository
 * under it only when the changes span more than one. */
export function changeRows(changes) {
  const spread = new Set(changes.map(change => repositoryLabel(change.repository))).size > 1;
  return changes.map(change => {
    const repository = repositoryLabel(change.repository);
    const title = change.title || change.branch || repository;
    const subtitle = [spread && title !== repository && repository, change.verdict?.summary].filter(Boolean).join(" · ");
    return { id: change.id, title, subtitle, label: change.label, studioUrl: change.verdict?.evidence || change.studioUrl };
  });
}

export function threadCard(data, meta) {
  const source = object(data);
  const attention = object(source.attention);
  const closedLabel = object(attention.status).key === "closed" ? text(object(attention.status).label) : "";
  const waiting = object(attention.waitingFor);
  const questions = list(source.questions).map(object).map(item => ({ id: text(item.id), question: text(item.question), answer: text(item.answer) }));
  const deliveries = list(source.deliveries).map(object).map(item => ({
    id: text(item.id),
    sequence: typeof item.sequence === "number" ? item.sequence : null,
    state: text(item.state) || "queued",
  }));
  const studioUrl = text(source.studioUrl);
  let studioOrigin = "";
  try {
    studioOrigin = new URL(studioUrl).origin;
  } catch {
    // No Studio link: no preview or change link is offered either.
  }
  const change = sourceChange(source.sourceChange, studioOrigin);
  const changes = list(source.sourceChanges).map(value => sourceChange(value, studioOrigin)).filter(Boolean);
  const focus = object(source.verdictFocus);
  const selected = text(focus.changeId) ? changes.find(item => item.id === focus.changeId) ?? (change?.id === focus.changeId ? change : null) : change;
  const verdict = selected?.verdict;
  // The one-time approval for the change's step, which only the card sees (`_meta`, never the model): submitting and
  // approving send it back.
  const approval = object(object(meta)["supabuild/approval"]);
  const openQuestions = questions.filter(item => !item.answer);
  return {
    kind: "thread",
    threadId: text(source.threadId),
    title: displayTitle(source, "Untitled thread"),
    state: closedLabel || text(attention.state) || "Working",
    stage: closedLabel ? "" : distinctStage(text(attention.state) || "Working", text(attention.stage)),
    work: text(source.state),
    waiting: text(waiting.message),
    actionRequired: waiting.actionRequired === true,
    openQuestions,
    deliveries,
    latestDelivery: deliveries.reduce((latest, item) => !latest || (item.sequence ?? 0) >= (latest.sequence ?? 0) ? item : latest, null),
    studioUrl,
    pullRequestUrl: PULL_REQUEST.test(text(source.pullRequest)) ? text(source.pullRequest) : "",
    // Studio adds a preview's `url` only while it opens; it must be Studio's own.
    previewUrl: list(source.previews).map(object).map(item => text(item.url)).find(url => studioOrigin && isStudioUrl(url, studioOrigin)) ?? "",
    change,
    changes,
    verdict: verdict ? { ...verdict, contract: focus.contract === true,
      title: changes.length > 1 ? selected.title || selected.repository : displayTitle(source, "Untitled thread"),
      row: verdict.rows.find(row => row.id === focus.obligationId) ?? null } : null,
    approvals: { submit: text(approval.submit_change), approve: text(approval.approve_change) },
    media: mediaFromMeta(meta, studioOrigin),
    studioOrigin,
    // The read itself, which the full page tells its timeline from (`thread-card-timeline.mjs`).
    read: source,
    // Every item the thread holds, which the card shows only some of (Studio sends at most eight in `_meta`).
    mediaCount: {
      images: list(source.media).filter(item => object(item).kind === "image").length,
      videos: list(source.media).filter(item => object(item).kind === "video").length,
    },
  };
}

/** The thread card's words for the change review and its notes, in one place. */
export const THREAD_WORDS = {
  verdict: {
    states: { failed: "Failed", passed: "Passed", needs_evidence: "Needs evidence", not_run: "Not run", running: "Running",
      out_of_date: "Out of date", unavailable: "Unavailable", error: "Error", no_contract: "No contract", merged_with_failures: "Merged with failures" },
    obligation: { fixing: "Fixing", failed: "Failed", needs_evidence: "Needs evidence", passed: "Passed", running: "Running", not_run: "Not run" },
    source: { ask: "Comes from the request", decision: "Comes from a decision", guidance: "Comes from guidance", rule: "Comes from a rule", knowledge: "Comes from knowledge" },
    inProgress: "In progress", report: "Verdict is set to report-only.", enforce: "Verdict is set to enforce.",
    stale: (previous, current) => `Result is for ${previous}. Latest is ${current}.`,
    fixing: n => `${n} ${n === 1 ? "fix" : "fixes"} still running.`,
    sentBack: n => `Chief sent ${n} failed ${n === 1 ? "obligation" : "obligations"} back to the thread.`,
    followUp: "If you merge now, Chief stops the fixes and opens a follow-up thread.",
    waits: "Merge waits for the contract to pass.", openFollowUp: "Open follow-up thread",
    title: "Verdict", contract: "Contract", locked: "Locked", open: "Open in Studio", evidence: "Open evidence",
    revise: "Revise contract", request: "Ask for more evidence", retry: "Try again", openVariables: "Open project variables",
  },
  delivered: "Delivered",
  media: (images, videos) => [images > 0 && `${images} ${images === 1 ? "image" : "images"}`, videos > 0 && `${videos} ${videos === 1 ? "video" : "videos"}`].filter(Boolean).join(" · "),
  files: (count, additions, deletions) => `${count} ${count === 1 ? "file" : "files"} +${additions} \u2212${deletions}`,
  mergingInto: base => base ? `Merging into ${base}` : "Merging",
  mergedInto: base => base ? `Merged into ${base}` : "Merged",
  submit: surfaceWords.submit,
  submitting: "Submitting…",
  submitted: "Submitted for review",
  approve: surfaceWords.approve,
  approving: "Approving…",
  approved: "Approved. Merging now.",
  openPreview: surfaceWords.openPreview,
  openPullRequest: surfaceWords.openPullRequest,
  openInStudio: surfaceWords.openInStudio,
  reviewInStudio: surfaceWords.reviewInStudio,
  openChangeInStudio: surfaceWords.openChangeInStudio,
  reviewChangeInStudio: surfaceWords.reviewChangeInStudio,
  needsWrite: project => `Submitting for review needs write access to Git${project ? ` on ${project}` : ""}.`,
  needsMerge: (project, canReview) => `${canReview ? "You can review; approving" : "Approving"} needs merge access${project ? ` on ${project}` : ""}.`,
  needsPullRequestMerge: "Approving a pull request needs merge access to Git on this project and write access to the repository on GitHub. An admin of this instance can also approve it.",
  held: "This change needs attention in Hamster.",
  showMedia: "Show the media",
  earlier: "Earlier on this thread",
  changes: "Changes",
  askHelp: "Sends your request to the thread's Chief.",
  closed: { blocked: "This thread is blocked. Open it in Hamster to continue.", failed: "This thread failed. To retry it, ask in this chat.", merged: "This change is merged.", stopped: "This thread was stopped, so its delivery agent takes no more messages. Message it in Hamster to reach Chief." },
  answerFirst: "To answer a question, reply in this chat.",
  chatCantRun: "This chat couldn’t run that. Review it in Hamster.",
  refused: "Hamster couldn’t do that. Review it in Hamster.",
};

/** What the change asks of this person next: `act` (submit or approve) when they can do it here, else `note`, the
 * plain reason they can't (a missing permission or Studio's blocker); both empty when nothing waits on them. */
export function changeStep(change) {
  if (!change) return { act: "", note: "" };
  const blocker = change.blockers[0] ?? "";
  switch (change.state) {
    case "available":
      if (change.canReview) return { act: "submit", note: "" };
      return { act: "", note: !change.access.review ? THREAD_WORDS.needsWrite(change.project) : blocker };
    case "pending":
      if (change.canApprove) return { act: "approve", note: "" };
      if (!change.access.approve) return { act: "", note: change.provider === "github" ? THREAD_WORDS.needsPullRequestMerge : THREAD_WORDS.needsMerge(change.project, change.access.review) };
      return { act: "", note: blocker };
    case "held": return { act: "", note: blocker || THREAD_WORDS.held };
    default: return { act: "", note: "" };
  }
}

/** The change step the card can run: `changeStep`'s `act` while the card holds that step's one-time approval, else
 * "". Studio refuses a step without one, so a card with no approval for it (one couldn't be made, or the host dropped
 * widget `_meta`) offers the change's Studio page instead of a button that would be refused. */
export function changeAct(card) {
  const { act } = changeStep(card.change);
  // Studio shows the merge warning for active fixes and the reason a contract blocks approval.
  if (act === "approve" && card.change?.verdict?.reviewInStudio) return "";
  return act && card.approvals[act] ? act : "";
}

/** The thread card's actions, at most two, primary first: `key` names what each does (submit, approve, pullRequest,
 * preview, change: the change's review page in Hamster, studio: the thread in Hamster). A change offers its next step and
 * the preview; a merged one its pull request (or Hamster) and the preview; a held one Hamster. Without a change, a
 * delivered thread offers its pull request and preview, any other thread Hamster, then its pull request or preview.
 * Never a button its person can't use: Submit and Approve need their approval (`changeAct`). */
export function threadActionPlan(card) {
  const preview = card.previewUrl ? [{ key: "preview", label: THREAD_WORDS.openPreview }] : [];
  const change = card.change;
  const plan = (() => {
    if (!change) {
      const studio = { key: "studio", label: THREAD_WORDS.openInStudio };
      const delivered = [...(card.pullRequestUrl ? [{ key: "pullRequest", label: THREAD_WORDS.openPullRequest }] : []), ...preview];
      if (card.work !== "completed") return [studio, ...delivered];
      return delivered.length ? delivered : [studio];
    }
    // The change's review page in Hamster, named apart from the thread's own "Open in Hamster"; the thread's page
    // when the change has no link.
    const changePage = review => change.studioUrl
      ? [{ key: "change", label: review ? THREAD_WORDS.reviewChangeInStudio : THREAD_WORDS.openChangeInStudio }]
      : [{ key: "studio", label: review ? THREAD_WORDS.reviewInStudio : THREAD_WORDS.openInStudio }];
    const act = changeAct(card);
    if (act === "submit") return [{ key: "submit", label: THREAD_WORDS.submit }, ...preview];
    if (act === "approve") return [{ key: "approve", label: THREAD_WORDS.approve }, ...preview];
    switch (change.state) {
      case "merged": return [...(card.pullRequestUrl ? [{ key: "pullRequest", label: THREAD_WORDS.openPullRequest }] : changePage(false)), ...preview];
      case "held": return changePage(false);
      case "approved": case "merging": return preview.length ? preview : changePage(false);
      default: return [...preview, ...changePage(true)];
    }
  })();
  return plan.slice(0, 2).map((action, index) => ({ ...action, primary: index === 0 }));
}


/** The muted line under the title: what the pill doesn't say. With a change: Delivered, the media, then the
 * files (or where it merged); otherwise the stage when it says more than the pill, open questions and a delivery that
 * hasn't landed. */
export function threadMeta(card) {
  const listed = card.mediaCount.images + card.mediaCount.videos > 0;
  const videos = listed ? card.mediaCount.videos : card.media.images.filter(image => image.video).length;
  const shown = THREAD_WORDS.media(listed ? card.mediaCount.images : card.media.images.length - videos, videos);
  const change = card.change;
  if (change) {
    const where = change.state === "merged" ? THREAD_WORDS.mergedInto(change.baseBranch)
      : change.state === "approved" || change.state === "merging" ? THREAD_WORDS.mergingInto(change.baseBranch)
      : change.fileCount ? THREAD_WORDS.files(change.fileCount, change.additions, change.deletions) : "";
    return [card.work === "completed" && THREAD_WORDS.delivered, shown, where].filter(Boolean).join(" · ");
  }
  const questions = card.openQuestions.length;
  const delivery = card.latestDelivery && card.latestDelivery.state !== "delivered" ? card.latestDelivery : null;
  return [
    card.stage,
    shown,
    questions > 0 && `${questions} open ${questions === 1 ? "question" : "questions"}`,
    delivery && `${delivery.sequence === null ? "Delivery" : `Delivery ${delivery.sequence}`}: ${(DELIVERY_LABELS[delivery.state] ?? "Pending").toLowerCase()}`,
  ].filter(Boolean).join(" · ");
}

export const DELIVERY_LABELS = { queued: "Queued", delivered: "Delivered", blocked: "Blocked", exhausted: "Failed", withdrawn: "Withdrawn" };

/** Whether every change the card shows for its thread is merged; false with no change to show. */
export function changesMerged(card) {
  const changes = card.changes.length ? card.changes : card.change ? [card.change] : [];
  return changes.length > 0 && changes.every(change => change.state === "merged");
}

/** Whether the line under the title already says the thread's changes merged: every change is merged and its stage is
 * "Merged" (`team_work/attention.rs` `derive`). Its change rows then carry no pill. A thread with every change merged
 * whose stage says something else (a question or knowledge waiting, or failed work whose changes merged from other
 * branches) keeps them. */
export function changesSaidMerged(card) {
  return changesMerged(card) && card.stage === "Merged";
}

/** What the card says about reaching the thread, or nothing. A question waiting for its answer is answered in the chat
 * (`update threads/<id>/questions/<id>`, which the host's agent can call). Blocked, failed or stopped work says why it
 * takes no message here. A stopped or failed thread's open question waits for nobody: Studio refuses its answer
 * (`team_work.rs` team.answer), for good once stopped and until a retry once failed, and no longer asks for one
 * (`team_work/attention.rs` `derive`). A failed or stopped thread whose change is merged says so and asks for no retry:
 * a member may approve a change whose session failed, and a merge ends the work of the thread that made it
 * (`team_work.rs` `end_merged_in_tx`, which stops it). Studio has no retry control for a failed thread; the chat's agent
 * retries it (`create threads/<id>/deliveries/<id>/retries`). */
export function threadNote(card) {
  if (card.work === "failed" || card.work === "stopped") return changesMerged(card) ? THREAD_WORDS.closed.merged : THREAD_WORDS.closed[card.work];
  if (card.openQuestions.length) return THREAD_WORDS.answerFirst;
  if (card.work === "blocked") return THREAD_WORDS.closed.blocked;
  return "";
}

export function threadsCard(data) {
  const threads = list(object(data).threads).map(object).map(item => ({
    id: text(item.id),
    title: displayTitle(item, "Untitled thread"),
    state: text(item.state) || text(object(object(item.teamWork).attention).state),
    stage: distinctStage(text(item.state) || text(object(object(item.teamWork).attention).state), text(item.stage) || text(object(object(item.teamWork).attention).stage)),
    studioUrl: text(item.studioUrl),
  }));
  const total = object(data).total;
  return { kind: "threads", threads, total: typeof total === "number" ? total : threads.length, studioUrl: text(object(data).studioUrl) };
}

const WHY = {
  appliesTo: reason => reason.key ? `Applies to ${reason.key}` : "",
  link: () => "Required by a linked decision",
  replacement: () => "Replaces an earlier decision",
  general: () => "Applies to all project work",
  unscopedRelevant: () => "Related to what you asked about",
  seed: () => "Related to what you asked about",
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
      studioUrl: text(value.studioUrl) || documentUrl(studioUrl, text(value.id)),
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

// Before a result arrives (and on a refusal, which declares no kind) the tool that opened the view decides. A retired card
// keeps its entry while hosts can hold the tool list that still binds it to this view: find_decisions draws no card now,
// and its result declares no kind. Drop the entry with the next view version (AGENTS.md).
const TOOL_KINDS = { open_decisions: "decisions", find_decisions: "decisions", show_decision: "decision", capture: "capture", show_thread: "thread", show_message: "message", get_guidance: "guidance", show_source: "source", show_question: "question", show_incident: "incident" };

/** Which card to draw: the kind the result declares, else the tool the host names. Either may be absent. */
export function cardKind(result, tool) {
  return cardMeta(result).kind || TOOL_KINDS[tool] || "";
}

/** Whether the view runs in ChatGPT, told by `window.openai.requestModal`, which ChatGPT's card frames have and Grok
 * Bot's `window.openai` shim lacks (the shim has callTool, sendFollowUpMessage, openExternal, requestDisplayMode,
 * setWidgetState, notifyIntrinsicHeight and requestClose). `setOpenInAppUrl` also counts, for a ChatGPT surface that
 * offers it. Grok Bot offers no fullscreen and is no ChatGPT side panel, so its cards keep the inline layout. */
export function isChatGPTHost(openai) {
  const host = object(openai);
  return typeof host.requestModal === "function" || typeof host.setOpenInAppUrl === "function";
}

/** Whether an inline list's Show all grows the card in place: only on a host that lists its display modes without
 * fullscreen (Grok's desktop app). A host that lists fullscreen (ChatGPT, Claude), or lists none, keeps its Show all fullscreen
 * when it can expand, and otherwise shows none. */
export function expandsInPlace(hostContext) {
  const modes = object(hostContext).availableDisplayModes;
  return Array.isArray(modes) && modes.length > 0 && !modes.includes("fullscreen");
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

/** JSON object embedded in a tool-result text block. Hosts sometimes wrap it in prose or pass the
 * structured object as a string. */
function jsonObjectFromText(value) {
  if (typeof value !== "string") return null;
  const start = value.indexOf("{");
  const end = value.lastIndexOf("}");
  if (start < 0 || end <= start) return null;
  try {
    const parsed = JSON.parse(value.slice(start, end + 1));
    return parsed && typeof parsed === "object" && !Array.isArray(parsed) ? parsed : null;
  } catch {
    return null;
  }
}

function linkRows(data) {
  const links = object(object(data).links);
  return [...list(links.outgoing), ...list(links.backlinks)];
}

/** Whether a result still names the linked documents. An empty links object, or documents with no
 * title or path, is what a truncated structured result looks like. */
function titledLinks(data) {
  return linkRows(data).some(link => {
    const target = object(object(link).document);
    return text(target.title) || text(target.path);
  });
}

/** A tool result with its structuredContent. Some hosts (Claude Desktop) hand the view a result without it; the
 * server's first text item is the same JSON, so it is read from there. A host that keeps structuredContent but
 * drops the link documents (Grok fullscreen) still has those documents in the JSON text, and that text fills
 * the links back in. A result that carries neither is returned as it is. */
export function withStructuredContent(result) {
  const source = object(result);
  const fromText = list(source.content).map(block => jsonObjectFromText(object(block).text)).find(Boolean) ?? null;
  let structured = source.structuredContent;
  if (typeof structured === "string") structured = jsonObjectFromText(structured);
  if (structured == null) return fromText ? { ...source, structuredContent: fromText } : result;
  if (typeof structured !== "object" || Array.isArray(structured)) return result;
  if (fromText && !titledLinks(structured) && titledLinks(fromText)) {
    return { ...source, structuredContent: { ...structured, links: fromText.links } };
  }
  return result;
}

/** Safe HTTP(S) URL for a card action link; rejects non-HTTP schemes, whitespace, and control characters. */
function safeHttpUrl(value) {
  const url = text(value);
  if (!url || /[\u0000-\u001f\u007f\s]/.test(url)) return "";
  try {
    const parsed = new URL(url);
    return (parsed.protocol === "https:" || parsed.protocol === "http:") && parsed.host ? url : "";
  } catch {
    return "";
  }
}

/** Connected source repositories, connection status and `show_source`'s connect row for MCP Card View. Never carries
 * OAuth tokens or URLs: Connect fetches its sign-in when clicked. */
export function sourceCard(data) {
  const source = object(data);
  const connect = connectRow(source);
  const provider = text(source.provider).toLowerCase();
  const repositories = list(source.repositories)
    .map(item => {
      const repo = object(item);
      const fullName = text(repo.fullName || repo.name);
      if (!fullName) return null;
      return {
        fullName,
        baseBranch: text(repo.baseBranch || repo.defaultBranch),
        private: repo.private === true,
      };
    })
    .filter(Boolean);
  const connected = typeof source.connected === "boolean"
    ? source.connected
    : provider === "our_git" || repositories.length > 0;
  const ready = typeof source.ready === "boolean" ? source.ready : connected;
  const statusLabel = text(source.statusLabel) || (
    provider === "our_git"
      ? (ready ? "Built-in Git" : "Unavailable")
      : connected
        ? (ready ? "Connected" : "Action needed")
        : "Not connected"
  );
  const summary = text(source.summary) || (
    repositories.length > 0
      ? ""
      : provider === "our_git"
        ? "This project keeps its code in Hamster."
        : "Connect GitHub or choose repositories in Hamster so threads can read and change code."
  );
  const actionLabel = text(source.actionLabel) || (
    !connected && provider !== "our_git" ? "Connect GitHub" : "Open in Hamster"
  );
  return {
    kind: "source",
    provider,
    connected,
    ready,
    statusLabel,
    summary,
    repositories,
    actionLabel,
    studioUrl: safeHttpUrl(source.studioUrl),
    ...(connect && { connect }),
  };
}

/** What `show_source` connects, by its `service`: the row's name, and the update that starts the sign-in. */
const CONNECT_SERVICES = {
  github: { name: "GitHub", connectedName: "GitHub", line: CARD_WORDS.githubLine, path: "github/installations" },
  "github-account": { name: "your GitHub account", connectedName: "Your GitHub account", line: CARD_WORDS.githubAccountLine, path: "github/account" },
  claude: { name: "Claude", connectedName: "Claude", line: CARD_WORDS.subscriptionLine("Claude"), path: "providers/subscription", body: "claude" },
  codex: { name: "Codex", connectedName: "Codex", line: CARD_WORDS.subscriptionLine("Codex"), path: "providers/subscription", body: "codex" },
  cursor: { name: "Cursor", connectedName: "Cursor", line: CARD_WORDS.subscriptionLine("Cursor"), path: "providers/subscription", body: "cursor" },
};

/** The source card's connect row for the service `show_source` was asked about, or null for an unknown one. */
export function connectRow(source) {
  const connect = object(source.connect);
  const service = CONNECT_SERVICES[text(connect.service)];
  if (!service) return null;
  const connected = connect.connected === true;
  return {
    service: text(connect.service),
    connected,
    title: connected ? service.connectedName : CARD_WORDS.connect(service.name),
    description: connected ? "" : service.line,
  };
}

/** The update a connect row's Connect button sends, marked as the card's (`via=card`): on a pinned host it is the one
 * call that starts a sign-in. */
export function connectCall(service) {
  const { path, body } = CONNECT_SERVICES[service];
  return { path: `${path}?via=card`, ...(body && { body }) };
}

/** A started sign-in: the page Connect opens, from the result's widget-only `_meta` on a pinned host and from the
 * result itself elsewhere, and what the person does after it. GitHub's device code opens its verification page, which
 * needs no Studio session. A refusal, or a result with no safe link, says why instead. */
export function connectOutcome(result) {
  if (result.isError) return { done: false, url: "", next: "", message: `${CARD_WORDS.signInNotStarted}${refusal(result, "source").message}`, retry: true, refresh: false };
  const data = object(result.structuredContent);
  const links = { ...data, ...object(object(result._meta)["supabuild/signIn"]) };
  const url = safeHttpUrl(links.verificationUri || links.redirectUrl || links.authorizationUrl);
  if (!url) return { done: false, url: "", next: "", message: CARD_WORDS.unreachable, retry: true, refresh: false };
  const next = data.codeEntry === true ? CARD_WORDS.pasteCode : text(links.userCode) ? CARD_WORDS.enterCode(text(links.userCode)) : "";
  return { done: true, url, next, attemptId: text(data.attemptId), codeEntry: data.codeEntry === true, message: "", retry: false, refresh: false };
}

/** What the model knows once Connect opened a sign-in: a subscription's attempt, which the code the person pastes
 * finishes. */
export function connectContext(row, outcome) {
  const started = `The person opened the sign-in for ${CONNECT_SERVICES[row.service].name} from the card.`;
  if (!outcome.attemptId) return `${started} Show the card again with show_source once they say it finished.`;
  return `${started} Its attemptId is ${outcome.attemptId}. ${outcome.codeEntry ? `When they paste the code, send it as the body of update providers/subscription/code?attempt=${outcome.attemptId}.` : `Check it with read providers/subscription/${outcome.attemptId}.`}`;
}

/** The card model for a result of the given kind. `input` is the tool's arguments, when known. */
export function cardModel(kind, result, input) {
  if (!result) return kind === "capture" ? captureCard({}, input) : { kind: "loading" };
  if (result.isError && object(object(result.structuredContent).error).code === CANCELLED) return cancelledCard(result, kind, input);
  if (result.isError) return refusal(result, kind);
  const data = result.structuredContent;
  switch (kind) {
    case "decisions": return decisionsCard(data);
    case "decision": return { ...decisionCard(data), project: cardProject(result) };
    case "capture": return captureCard(data, input);
    case "thread": return threadCard(data, result._meta);
    case "message": return messageCard(data);
    case "threads": return threadsCard(data);
    case "guidance": return guidanceCard(data);
    case "source":
    case "github": return sourceCard(data);
    case "question": return questionCard(data);
    case "incident": return incidentCard(data);
    default: return { kind: "error", code: "unknown_card", message: "This card can't show that result.", hint: "" };
  }
}

/** What a polled capture read means: keep polling, show the new state, or stop on a refusal. */
export function pollStep(result) {
  if (!result.isError) return ["working", "input_required"].includes(captureCard(result.structuredContent).status) ? "open" : "settled";
  return retries(object(object(result.structuredContent).error)) ? "retry" : "refused";
}

/** The `update` path that answers Chief's request in a Discovery ask with one of its options. */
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

/** Cards whose tool starts a Chief ask (`capture` creates `discovery`). The host stops waiting, but the ask keeps
 * running in Studio, and a cancelled call returns nothing that names it, so the card can't tell what it did. Every
 * other card's tool only reads (or, for `get_guidance`, searches without a model), so nothing was saved. */
const STARTS_AN_ASK = new Set(["capture"]);

function cancelledCard(result, kind, input) {
  if (STARTS_AN_ASK.has(kind)) {
    // The cancelled result holds only Studio's origin, no project or document to review, so the card links nothing.
    return { kind: "cancelled", message: "You stopped waiting for this capture. Chief may still finish it, so check in Hamster whether it saved a document before capturing again.", studioUrl: "", title: text(object(input).title) };
  }
  return { kind: "cancelled", message: "Cancelled. Nothing was saved.", studioUrl: text(object(result.structuredContent).studioUrl) };
}

/** The model's view of a cancelled capture: unknown, so it must not be taken for one that saved nothing. */
export function cancelledCaptureContext(card) {
  return `Hamster capture ${fence(card.title)}: the person stopped waiting before Hamster answered, so whether Chief saved a document is unknown; Chief may still finish it. Do not assume it was not captured; check in Hamster before capturing again.`;
}

/** A decision's result. Studio words a decide refusal itself (`recovery`, the sentence the card shows; the card links
 * Studio itself) and returns it as an outcome (`structuredContent.error`); only a server fault is an error. A changed,
 * missing or host-refused decision re-reads the card (`refresh`), which shows what is true now;
 * a host may turn any result into a rejection, so a host refusal is no verdict until the re-read says so. A refusal
 * that retrying can't help links `studioUrl`, the decision's Studio page, and the card offers that instead. A host
 * error that carries none of Studio's JSON never reached Studio, so it can be retried. The thread card's change actions
 * (submit_change, approve_change) share it with their own `words` (`chatCantRun`, `refused`). */
export function decideOutcome(result, studioUrl = "", words = CARD_WORDS) {
  const error = object(object(object(result).structuredContent).error);
  const code = typeof error.code === "string" ? error.code : "";
  if (code === HOST_REFUSED) return { done: false, message: words.chatCantRun, retry: false, refresh: true, studioUrl, host: true };
  if (!code) return result.isError ? { done: false, message: CARD_WORDS.unreachable, retry: true, refresh: false } : { done: true, message: "", retry: false, refresh: false };
  const retry = error.retryable === true;
  // A schema refusal (`invalid_input`) is the input check every tool shares, worded for a model; every other refusal's
  // `recovery` is Studio's sentence for the card.
  const worded = code !== "invalid_input" && typeof error.recovery === "string" && error.recovery;
  const outcome = { done: false, message: worded || words.refused, retry, refresh: stale(code) };
  return retry ? outcome : { ...outcome, studioUrl };
}

/** A refused decision after the card re-read it. Studio refuses a click made at an earlier project revision, so a
 * proposal that still awaits a decision says it changed and offers Accept and Reject again at the new revision; after
 * a host refusal it offers the same click again. One that is decided now (by an earlier attempt of this click, or by
 * someone else) shows its new standing alone. A proposal this person can no longer decide keeps the refusal. A re-read
 * that fails after a host refusal is a fault on the way to Studio, not a verdict: the same click may be retried (it
 * replays), and Studio is linked. After a refusal Studio confirmed, a failed re-read keeps it. */
export function rereadOutcome(outcome, card) {
  if (card.kind !== "decision") return outcome.host ? { done: false, message: CARD_WORDS.unreachableOrStudio, retry: true, refresh: false, studioUrl: outcome.studioUrl } : outcome;
  if (card.document.standing !== "proposed") return { done: true, message: "", retry: false, refresh: false };
  if (!card.canDecide) return outcome;
  return outcome.host
    ? { done: false, message: CARD_WORDS.nothingDecided, retry: true, refresh: false }
    : { done: false, message: CARD_WORDS.changed, retry: true, refresh: false, calm: true };
}

/** The states a change reaches by passing the step the person clicked: Submit sends it for approval, Approve merges it. */
const PAST_STEP = { submit: ["pending", "approved", "merging", "merged"], approve: ["approved", "merging", "merged"] };

/** A refused Submit or Approve after the card re-read the thread (`read`, null when it couldn't be read). Studio refuses
 * a click made at an earlier head, so a change still at the clicked step is offered again under a new operation. One
 * past it (an earlier attempt of this click landed, or someone else acted) is done. Any other re-read (a blocker
 * appeared, the person lost access, the change is held or gone) means the step did not happen: the refusal stands, and
 * the card says what Studio said. */
export function settleChangeOutcome(outcome, read, action) {
  if (outcome.done || !read) return outcome;
  if (changeStep(read.change).act === action) return { ...outcome, retry: true, calm: true, studioUrl: undefined };
  return PAST_STEP[action].includes(read.change?.state) ? { done: true, message: "", retry: false, refresh: false } : outcome;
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
  return { ...row, title: card.document.title, standing: card.document.standing, waitingOnYou: row.waitingOnYou && card.document.standing === "proposed", proposedBy: card.document.standing === "proposed" ? card.proposedBy : null };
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

/** The capture card's words for what Hamster's receipt says this turn saved. They assert only that: the turn may also
 * have recorded a decision on a saved document, and a person may decide later, so Hamster shows where it stands. An
 * empty list proves only that this turn saved nothing, not that nothing waits: Chief may have found one already. */
export const CAPTURE_WORDS = {
  savedTitle: "Saved to the project's knowledge",
  saved: "Chief saved this. Every agent on the team follows it once it's accepted.",
  savedThenFailed: "Chief saved this, then stopped with an error, so don't capture it again. Every agent on the team follows it once it's accepted.",
  savedNothing: "Chief saved nothing to the project's knowledge this time. Here is what Chief said:",
  savedNothingSilent: "Chief saved nothing to the project's knowledge this time.",
};

/** What a capture's turn saved, for the model: how many documents and where Studio shows them. */
function savedDocuments(saved) {
  const where = saved.map(item => item.studioUrl || item.documentId).join(", ");
  return `saved ${saved.length === 1 ? "1 document" : `${saved.length} documents`} to the project's knowledge (${where}); Hamster shows where each stands, including whether it still needs a decision`;
}

/** The model's view of a capture. Every state replaces the last, so an answered question is never asked again. */
export function captureContext(card) {
  const capture = `Hamster capture ${card.invocationId || fence(card.title)}`;
  switch (card.status) {
    case "input_required": {
      const open = card.requests.map(request => `${request.requestId}: ${fence(request.prompt)}`).join("; ");
      return `${capture} is input_required. Open requests: ${open}. Answer with update discovery/${card.invocationId}/requests/<requestId>, the answer as body.`;
    }
    case "completed": {
      const reply = `Chief's reply: ${fence(card.resultText)}.`;
      if (card.proposed === null) return `${capture} completed. ${reply} Check in Hamster whether it saved a document: ${card.studioUrl}.`;
      if (!card.proposed.length) return `${capture} completed without saving anything to the project's knowledge. ${reply} Tell the person what Chief said.`;
      return `${capture} completed and ${savedDocuments(card.proposed)}. ${reply}`;
    }
    case "failed":
      if (!card.proposed?.length) return `${capture} failed: ${fence(card.errorMessage)}.${card.resultText ? ` Before it ended, Chief wrote: ${fence(card.resultText)}.` : ""} No question is open.`;
      return `${capture} ${savedDocuments(card.proposed)}. Its turn then failed: ${fence(card.errorMessage)}. Do not capture it again; a new capture would save it a second time. No question is open.`;
    case "cancelled":
      return `${capture} was cancelled. No question is open.${card.proposed?.length ? ` It ${savedDocuments(card.proposed)}. Those documents are kept.` : ""}`;
    case "working": return `${capture} is working. Chief is drafting the document; no question is open.`;
    default: return `${capture} is waiting to start. No question is open.`;
  }
}

/** The model's view of a capture whose status the card stopped reading: Studio refused the read, or it ran past the polling limit. */
export function captureStoppedContext(card, refusalCode) {
  const capture = `Hamster capture ${card.invocationId || fence(card.title)}`;
  return refusalCode
    ? `${capture}: Hamster refused the status read (${refusalCode}), so the card no longer tracks it. Check its state in Hamster: ${card.studioUrl}.`
    : `${capture} is still running after 10 minutes; the card stopped checking. Check its state in Hamster: ${card.studioUrl}.`;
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

/** What a card asks its host to open for a clicked link: Studio's own routes (`#thread=…`, or `/#settings/…` in
 * Markdown) on the thread's Studio `origin`, any other link as it is. Null for a plain `#fragment` (a footnote), which
 * stays in place, and "" for a route when the origin is not known. */
export function hostLink(href, origin) {
  const link = text(href);
  if (!link || /^#[\w-]*$/.test(link)) return null;
  const route = /^\/?(#.*)$/.exec(link)?.[1];
  if (!route) return link;
  return origin ? `${origin}/${route}` : "";
}

/** Only Studio's own pages open through the host's external-link path. */
/** Text with its Markdown links to this Studio (`studioUrl`'s origin) as parts a card renders as links, such as the
 * Source settings link Studio adds to a delivery question, and each Settings page it names by its path as a link to
 * that page. Any other link stays its text, as written. */
export function proseParts(value, studioUrl) {
  const source = text(value);
  let origin = "";
  try { origin = new URL(text(studioUrl)).origin; } catch { origin = ""; }
  const parts = [];
  const plain = words => parts.push(...(origin
    ? settingsParts(words).map(part => part.href ? { ...part, href: `${origin}/${part.href}` } : part)
    : [{ text: words }]));
  let last = 0;
  for (const match of source.matchAll(/\[([^\[\]\n]{1,200})\]\((https?:\/\/[^\s()<>]+)\)/g)) {
    if (!origin || !isStudioUrl(match[2], origin)) continue;
    if (match.index > last) plain(source.slice(last, match.index));
    parts.push({ text: match[1], href: match[2] });
    last = match.index + match[0].length;
  }
  if (last < source.length) plain(source.slice(last));
  return parts;
}

export function isStudioUrl(url, origin) {
  try {
    const parsed = new URL(url);
    return (parsed.protocol === "https:" || parsed.protocol === "http:") && parsed.origin === origin;
  } catch {
    return false;
  }
}
