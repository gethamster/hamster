import test from "node:test";
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import {
  captureActivity, captureContext, cancelledCaptureContext, CAPTURE_WORDS, distinctStage, cardModel, decisionContext, documentUrl, elapsed, fence, isStudioUrl, keepPolling,
  cardMeta, cardProject, inProject, captureStoppedContext, followUpResult, hostShowsTitle, isChatGPTHost, isFullLayout, nextPollDelay, whyText, cardKind, expandsInPlace, isEntrypoint, pollStep, answerPath, answerOutcome, decideOutcome, hostRefused, toolCancelled, withStructuredContent,
  rereadOutcome, decisionLabel, operationFor, pendingOperation, refreshedRow, decisionsCard, decisionFacts, meaningLink, relationGroups, rowMeta,
  CARD_WORDS, decisionNote, inlineChips, inlineText, personChip, replacedBy, REREAD_ON_VIEW_MS, rereadOnView, rereadApplies,
  changeAct, changeRows, changeStep, hostLink, proseParts, changesMerged, changesSaidMerged, THREAD_WORDS, threadActionPlan, threadNote, threadMeta,
  captureStudioUrl, settleChangeOutcome, mediaFromMeta, memberVideoUrl, pictureSource, previewToLoad,
  connectCall, connectContext, connectOutcome,
  messageReplyPath, questionCard, questionAnswerPath, questionAnswerOutcome, incidentCard,
} from "./mcp-apps-cards.mjs";

// decide_proposal's results as the server's `decided()` writes them; a server test keeps this file current.
const DECIDED = JSON.parse(readFileSync(new URL("./mcp-apps-decide-fixtures.json", import.meta.url), "utf8"));

const PROJECT = "11111111-1111-4111-8111-111111111111";
const DOC = "22222222-2222-4222-8222-222222222222";
const OTHER = "33333333-3333-4333-8333-333333333333";
const ORIGIN = "https://studio.example";
const docUrl = id => `${ORIGIN}/#knowledge&project=${PROJECT}&doc=${id}`;
const KNOWLEDGE = `${ORIGIN}/#knowledge&project=${PROJECT}`;
const ok = structuredContent => ({ structuredContent, isError: false });
const summary = (id, title, standing, extra = {}) => ({ id, path: `decisions/${id}.md`, revision: "r1", type: "decision", title, status: standing, standing, appliesTo: [], studioUrl: docUrl(id), ...extra });

test("on the old tool list, show_message still draws the message card when its result declares no kind", () => {
  // The current tool list binds show_message to no view, but ChatGPT and Claude keep a connector's cached list, which
  // still does. Before its result arrives, or from a host that drops `_meta`, the tool that opened the view picks the card.
  const result = ok({ messageId: "m1", from: { memberId: "a", name: "Ana" }, to: [{ memberId: "b", name: "Bo", state: "pending", respondedAt: null }], body: "Ship it?", replyTo: null, sentAt: "2026-11-04T00:00:00Z", yourState: "pending", replies: [], untrusted: ["from", "to", "body", "replies"] });
  assert.equal(cardMeta(result).kind, "");
  const card = cardModel(cardKind(result, "show_message"), result);
  assert.equal(card.kind, "message", JSON.stringify(card));
  assert.equal(card.body, "Ship it?");
  assert.equal(card.yourState, "pending");
});

test("a sender's access request settled by its grant reads Access given, not Got it", () => {
  const to = [
    { memberId: "b", name: "Bo", state: "acknowledged", respondedAt: null, accessGiven: true },
    { memberId: "c", name: "Cy", state: "acknowledged", respondedAt: null, connectionId: "k" },
  ];
  const result = ok({ kind: "message", messageId: "m1", from: { memberId: "a", name: "Ana" }, to, body: "Can I approve?", replyTo: null, sentAt: "2026-11-04T00:00:00Z", yourState: "", replies: [], untrusted: ["from", "to", "body", "replies"] });
  const card = cardModel("message", result);
  assert.deepEqual(card.recipients.map(person => person.accessGiven), [true, false]);
  assert.equal(CARD_WORDS.accessGiven, "Access given");
});

test("a cancelled capture stays cancelled in its card and model context", () => {
  const result = ok({ invocationId: DOC, status: "cancelled", published: [{ documentId: OTHER, studioUrl: docUrl(OTHER) }] });
  const card = cardModel("capture", result);
  assert.equal(card.status, "cancelled");
  assert.equal(pollStep(result), "settled");
  assert.match(captureContext(card), /was cancelled/);
  assert.doesNotMatch(captureContext(card), /waiting to start/);
  assert.match(captureContext(card), /Those documents are kept/);
  assert.equal(captureStudioUrl(card), docUrl(OTHER));
});

test("on the old tool list, capture still draws the capture card, polling and questions included, when its result declares no kind", () => {
  // The current tool list binds capture to no view, but a host's cached list still does. Before its result arrives, or
  // from a host that drops `_meta`, the tool that opened the view picks the card, and the card keeps polling and asking.
  const working = ok({ invocationId: "conv-1", createdAt: "2026-11-04T00:00:00Z", status: "working" });
  assert.equal(cardMeta(working).kind, "");
  assert.equal(cardKind(working, "capture"), "capture");
  assert.equal(cardModel(cardKind(working, "capture"), working).status, "working");
  assert.equal(pollStep(working), "open");
  const asking = ok({ invocationId: "conv-1", createdAt: "2026-11-04T00:00:00Z", status: "input_required", inputRequests: { "q-1": { requestId: "q-1", prompt: "Replace it?", options: [{ id: "replace", label: "Replace it" }, { id: "beside", label: "Keep both" }] } } });
  const card = cardModel(cardKind(asking, "capture"), asking);
  assert.equal(card.kind, "capture", JSON.stringify(card));
  assert.deepEqual(card.requests[0].options.map(option => option.label), ["Replace it", "Keep both"]);
});

test("decisions keep the server's order", () => {
  const card = cardModel("decisions", ok({
    revision: "r1",
    decisions: [summary(DOC, "Ship CSV export", "accepted"), summary(OTHER, "Export uses UTF-8", "proposed"), summary(PROJECT, "Old rule", "historical")],
    total: 42,
    studioUrl: KNOWLEDGE,
  }));
  assert.equal(card.kind, "decisions");
  assert.equal(card.total, 42);
  assert.equal(cardModel("decisions", ok({ decisions: [summary(DOC, "A", "accepted")] })).total, 1);
  assert.deepEqual(card.decisions.map(item => item.standing), ["accepted", "proposed", "historical"]);
  assert.equal(card.studioUrl, KNOWLEDGE);
});

test("a host on the tool list from before find_decisions drew no card still draws its matches as a decisions list", () => {
  const found = ok({ revision: "r1", query: "checkout", decisions: [summary(DOC, "Retry once", "accepted")], studioUrl: KNOWLEDGE, untrusted: ["decisions"] });
  const card = cardModel(cardKind(found, "find_decisions"), found);
  assert.equal(card.kind, "decisions", "not the error card");
  assert.equal(card.mode, "find");
  assert.equal(card.query, "checkout");
  assert.deepEqual(card.decisions.map(item => item.title), ["Retry once"]);
  const none = ok({ revision: "r1", query: "kubernetes autoscaling", decisions: [], studioUrl: KNOWLEDGE, untrusted: ["decisions"] });
  const empty = cardModel(cardKind(none, "find_decisions"), none);
  assert.equal(empty.kind, "decisions", "an empty search is a search, not an empty open");
  assert.deepEqual([empty.mode, empty.query, empty.decisions.length], ["find", "kubernetes autoscaling", 0]);
  assert.equal(cardModel("decisions", ok({ decisions: [] })).mode, "open");
});

test("without toolInfo, the card comes from the result's declared kind, and an empty open is the entrypoint", () => {
  const declared = kind => ({ ...ok({ threads: [], studioUrl: KNOWLEDGE }), _meta: { "supabuild/card": { kind, title: "Thread" } } });
  assert.equal(cardKind(declared("threads"), ""), "threads");
  assert.deepEqual(cardMeta(declared("threads")), { kind: "threads", title: "Thread" });
  assert.deepEqual(cardMeta(null), { kind: "", title: "" });
  assert.equal(cardModel(cardKind(declared("threads"), ""), declared("threads")).kind, "threads");
  assert.equal(cardKind(declared("threads"), "show_decision"), "threads");
  assert.equal(cardKind(ok({}), ""), "");
  assert.equal(cardKind(null, ""), "");
  assert.equal(cardModel("", null).kind, "loading");
  assert.equal(cardModel("", ok({})).kind, "error");
  assert.equal(isEntrypoint("", null, null), true);
  assert.equal(isEntrypoint("open_decisions", null, null), true);
  assert.equal(isEntrypoint("", { title: "CSV first" }, null), false);
  assert.equal(isEntrypoint("capture", null, null), false);
  assert.equal(isEntrypoint("", null, ok({})), false);
});

test("a decision row's snippet is one line, from the snippet or else the rationale", () => {
  const card = cardModel("decisions", ok({ decisions: [summary(DOC, "A", "accepted", { rationale: "First line.\nSecond line." }), summary(OTHER, "B", "proposed")] }));
  assert.deepEqual(card.decisions.map(item => item.snippet), ["First line.", ""]);
});

test("a rationale reads as the text Studio renders, without inline Markdown marks", () => {
  assert.equal(inlineText("the freeze rules out a new column on `events`."), "the freeze rules out a new column on events.");
  assert.equal(inlineText("**Hold** at _25%_ per [the bar](cutover-rollback-bar.md)"), "Hold at 25% per the bar");
  assert.equal(inlineText("snake_case_name and 2 * 3 * 4 stay"), "snake_case_name and 2 * 3 * 4 stay");
  const card = cardModel("decisions", ok({ decisions: [summary(DOC, "A", "accepted", { rationale: "No column on `events`." })] }));
  assert.equal(card.decisions[0].snippet, "No column on events.");
});

test("a row that isn't a decision names its type", () => {
  const card = cardModel("decisions", ok({ decisions: [summary(DOC, "Faster checkout", "proposed", { type: "intent" }), summary(OTHER, "Retry once", "accepted", { type: "Decision" }), summary(PROJECT, "Untyped", "reference", { type: null })] }));
  assert.deepEqual(card.decisions.map(item => item.typeLabel), ["Intent", "", ""]);
  assert.equal(cardModel("decision", ok({ document: { ...summary(DOC, "Faster checkout", "proposed", { type: "intent" }), content: "" } })).document.typeLabel, "Intent");
  assert.equal(cardModel("decision", ok({ document: { ...summary(DOC, "Retry once", "accepted"), content: "" } })).document.typeLabel, "");
});

test("show_decision drops frontmatter and turns links into chips with Studio URLs", () => {
  const card = cardModel("decision", ok({
    revision: "r1",
    document: { ...summary(DOC, "Allow optional checks", "proposed"), content: "---\ntype: decision\n---\n# Allow optional checks\n\nBody.", rationale: "Teams asked." },
    links: {
      outgoing: [{ rel: "supersedes", document: summary(OTHER, "Keep org checks", "accepted") }, { rel: "references", document: summary(PROJECT, "Notes", "reference") }],
      backlinks: [{ rel: "supersedes", document: summary(PROJECT, "Newer rule", "proposed") }],
      unresolved: [{ rel: "constrained_by", target: "scopes/missing.md" }],
    },
  }));
  assert.equal(card.kind, "decision");
  assert.equal(card.document.body, "# Allow optional checks\n\nBody.");
  assert.equal(card.document.rationale, "Teams asked.");
  assert.deepEqual(card.document.appliesTo, []);
  assert.deepEqual(cardModel("decision", ok({ document: { ...summary(DOC, "A", "accepted"), appliesTo: ["reports", " ", "exports"] } })).document.appliesTo, ["reports", "exports"]);
  assert.deepEqual(card.links.map(link => [link.label, link.title]), [["Supersedes", "Keep org checks"], ["Superseded by", "Newer rule"], ["References", "Notes"]]);
  assert.equal(card.links[0].studioUrl, docUrl(OTHER));
  assert.deepEqual(card.links.map(link => [link.standing, decisionLabel(link)]), [["accepted", "Accepted"], ["proposed", "Proposed"], ["reference", "Reference"]]);
});

test("decision cards carry canDecide and the reviewed revision", () => {
  const document = { ...summary(DOC, "Allow optional checks", "proposed"), content: "" };
  const card = cardModel("decision", ok({ revision: " r2 ", canDecide: true, document }));
  assert.equal(card.canDecide, true);
  assert.equal(card.revision, "r2");
  assert.equal(cardModel("decision", ok({ revision: "r2", canDecide: "true", document })).canDecide, false);
  assert.equal(cardModel("decision", ok({ document })).canDecide, false);
  assert.equal(cardModel("decision", ok({ document })).revision, "");
});

test("a proposal's links that do not open are said on its card", () => {
  const document = { ...summary(DOC, "Ship CSV export", "proposed"), content: "" };
  const linkWarning = "1 link in this document does not open: notes/gone.md.";
  assert.equal(cardModel("decision", ok({ document: { ...document, linkWarning } })).document.linkWarning, linkWarning);
  assert.equal(cardModel("decision", ok({ document })).document.linkWarning, "");
});

test("scope links show Depends on chips", () => {
  const card = cardModel("decision", ok({
    document: { ...summary(DOC, "Ship CSV export", "proposed"), content: "" },
    links: {
      outgoing: [{ rel: "depends_on", document: summary(OTHER, "Export uses UTF-8", "accepted") }],
      backlinks: [{ rel: "depends_on", document: summary(PROJECT, "Scheduled exports", "proposed") }],
    },
  }));
  assert.deepEqual(card.links.map(link => [link.label, link.title]), [["Depends on", "Export uses UTF-8"], ["Needed by", "Scheduled exports"]]);
});

const NOW = new Date("2026-11-05T12:00:00Z");
const AT = "2026-11-05T09:00:00Z";
const decided = (standing, extra = {}, doc = {}) => cardModel("decision", ok({
  document: { ...summary(DOC, "Freeze DDL", standing, { appliesTo: ["clickhouse-events-ddl", "frankfurt-cutover"] }), content: "", rationale: "One moving part at a time.", ...doc },
  ...extra,
}));
const receipt = (action, channel, rationale) => ({ receipts: [{ id: "r", action, actor: "Sarah Chen", at: AT, channel, rationale }] });
const constrained = { outgoing: [{ rel: "constrained_by", document: summary(OTHER, "Rollback bar", "accepted") }, { rel: "references", document: summary(PROJECT, "Notes", "reference") }] };

test("the person chip names who stands behind the document: the proposer, else the newest decision; none when superseded", () => {
  assert.deepEqual(personChip(decided("proposed", { proposedBy: { actor: "Jordan Kim", at: AT } }), "en-US", NOW), { verb: "Proposed", actor: "Jordan Kim", date: "Nov 5", channel: "" });
  assert.deepEqual(personChip(decided("accepted", receipt("accept", "mcp-app", "")), "en-US", NOW), { verb: "Accepted", actor: "Sarah Chen", date: "Nov 5", channel: "from a card in chat" });
  assert.equal(personChip(decided("historical", receipt("reject", "studio", "")), "en-US", NOW).verb, "Rejected");
  assert.equal(personChip(decided("historical", receipt("retire", "system", "")), "en-US", NOW).verb, "Archived");
  assert.equal(personChip(decided("proposed")), null, "no proposer known");
  const superseded = decided("historical", { ...receipt("accept", "studio", ""), links: { backlinks: [{ rel: "supersedes", document: summary(OTHER, "Per-tier cap", "accepted") }] } });
  assert.equal(personChip(superseded), null);
  assert.equal(CARD_WORDS.personName("Proposed", "Jordan Kim", "Nov 5"), "Proposed by Jordan Kim, Nov 5");
});

test("the one relation chip carries the meaning and folds in the rest as +N", () => {
  const proposal = inlineChips(decided("proposed", { links: constrained }));
  assert.deepEqual([proposal.link.label, proposal.link.title, proposal.more], ["Constrained by", "Rollback bar", 1]);
  const supersedes = { outgoing: [...constrained.outgoing, { rel: "supersedes", document: summary(PROJECT, "Flat cap", "accepted") }] };
  assert.equal(meaningLink(decided("proposed", { links: supersedes })).label, "Supersedes");
  const superseded = decided("historical", { links: { backlinks: [{ rel: "constrained_by", document: summary(OTHER, "B", "accepted") }, { rel: "supersedes", document: summary(PROJECT, "Newer", "accepted") }] } });
  assert.deepEqual([replacedBy(superseded).label, meaningLink(superseded).title], ["Superseded by", "Newer"]);
  assert.equal(meaningLink(decided("accepted", { links: constrained })).label, "Constrained by", "else the first in link order");
  // A newer document still awaiting a decision doesn't yet supersede anything.
  assert.equal(replacedBy(decided("accepted", { links: { backlinks: [{ rel: "supersedes", document: summary(PROJECT, "Newer", "proposed") }] } })), null);
  assert.deepEqual(inlineChips(decided("accepted")), { person: null, link: null, more: 0 });
  assert.equal(CARD_WORDS.more(2), "+2");
  assert.equal(CARD_WORDS.moreName(1), "1 more relation");
  assert.equal(CARD_WORDS.moreName(3), "3 more relations");
});

test("a rejecting or retiring person's note takes the reason line's place", () => {
  assert.equal(decisionNote(decided("historical", receipt("reject", "studio", "Shard reads caused the timeouts."))), "Shard reads caused the timeouts.");
  assert.equal(decisionNote(decided("historical", receipt("retire", "studio", "Office Wi-Fi hid it."))), "Office Wi-Fi hid it.");
  assert.equal(decisionNote(decided("accepted", receipt("accept", "studio", "Agreed."))), "");
  assert.equal(decisionNote(decided("historical", receipt("reject", "studio", ""))), "");
});

test("each link says which relation it is and from which side; its label is only its words", () => {
  const card = decided("accepted", { links: {
    outgoing: [{ rel: "constrained_by", document: summary(OTHER, "Rollback bar", "accepted") }, { rel: "has", document: summary(PROJECT, "Part", "reference") }],
    backlinks: [{ rel: "constrained_by", document: summary(PROJECT, "Cohort reads", "accepted") }],
  } });
  assert.deepEqual(card.links.map(link => [link.rel, link.direction, link.label]),
    [["constrained_by", "outgoing", "Constrained by"], ["constrained_by", "backlink", "Constrains"]]);
  assert.deepEqual(relationGroups(card.links).map(group => [group.key, group.label, group.links.length]),
    [["constrained_by:outgoing", "Constrained by", 1], ["constrained_by:backlink", "Constrains", 1]]);
});

test("fullscreen facts: who stands behind it (or what superseded it), and Applies to", () => {
  const card = decided("accepted", { ...receipt("accept", "mcp-app", ""), links: { outgoing: [{ rel: "references", document: summary(OTHER, "Notes", "reference") }], backlinks: [{ rel: "references", document: summary(OTHER, "Notes", "reference") }] } });
  const facts = decisionFacts(card, "en-US", NOW);
  assert.deepEqual(facts.map(fact => [fact.kind, fact.label]), [["person", "Accepted"], ["tags", "Applies to"]]);
  const superseded = decisionFacts(decided("historical", { ...receipt("accept", "studio", ""), links: { backlinks: [{ rel: "supersedes", document: summary(OTHER, "Per-tier cap", "accepted") }] } }), "en-US", NOW);
  assert.deepEqual([superseded[0].kind, superseded[0].label, superseded[0].link.title], ["link", "Superseded by", "Per-tier cap"]);
  assert.deepEqual(decisionFacts(decided("proposed", { proposedBy: { actor: "Jordan Kim", at: AT } }, { appliesTo: [] }), "en-US", NOW).map(fact => fact.label), ["Proposed"]);
});

test("a list row names who proposed it, or that it needs the person's decision where they can decide; others, and a proposal with no known proposer, say why they hold", () => {
  const rows = [
    summary(DOC, "Hold at 25%", "proposed", { rationale: "Clean since Sep 22.", proposedBy: { actor: "Jordan Kim", at: AT } }),
    summary(OTHER, "Slack alerts", "proposed", { type: "Scope" }),
    summary(PROJECT, "Freeze DDL", "accepted", { type: "Scope", rationale: "Pending ALTERs re-ran.\nMore." }),
  ];
  const decider = decisionsCard({ decisions: rows, canDecide: true });
  assert.deepEqual(decider.decisions.map(row => rowMeta(row, true, "en-US", NOW)), [
    { text: "Awaiting your decision ·\u00a0Jordan Kim", name: "Awaiting your decision, proposed by Jordan Kim", person: null },
    { text: "Awaiting your decision", name: "Awaiting your decision", person: null },
    { text: "Scope · Pending ALTERs re-ran.", name: "Scope · Pending ALTERs re-ran.", person: null },
  ]);
  assert.deepEqual(decider.decisions.slice(0, 2).map(row => rowMeta(row, false, "en-US", NOW)), [
    { text: "Jordan Kim ·\u00a0Nov 5", name: "Proposed by Jordan Kim, Nov 5", person: { actor: "Jordan Kim", at: AT } },
    { text: "Scope", name: "Scope", person: null },
  ]);
  assert.equal(decisionsCard({ decisions: rows }).canDecide, false);
  assert.equal(refreshedRow({ ...decider.decisions[0], id: DOC }, decided("accepted")).proposedBy, null);
});

test("refusals become the error card, with the decision and unavailable copy", () => {
  const refusal = (code, message) => ({ isError: true, structuredContent: { error: { code, status: 404, message, retryable: false, recovery: "" } } });
  assert.deepEqual(cardModel("decision", refusal("not_found", "The requested item was not found.")),
    { kind: "error", code: "not_found", message: "This decision isn't in this project, or you can't see it.", hint: "" });
  assert.equal(cardModel("decisions", refusal("unavailable", "Knowledge is starting.")).hint, "Try again in a moment.");
  assert.equal(cardModel("guidance", refusal("forbidden", "No access.")).message, "No access.");
  assert.equal(cardModel("thread", refusal("not_found", "The requested item was not found.")).message, "This thread isn't in this project, or you can't see it.");
  assert.equal(cardModel("decisions", refusal("invalid_input", "These arguments don't fit find_decisions: \"\" is shorter than 1 character")).message, "This request couldn't be read. Ask again in other words.");
  assert.equal(cardModel("thread", { isError: true }).message, "Hamster could not complete this request.");
  assert.deepEqual(cardModel("decision", hostRefused()), { kind: "error", code: "host_refused", message: "This host couldn't run that.", hint: "Try again in a moment." });
});

test("a cancelled call leaves the skeleton for a cancelled card that opens Studio when it can", () => {
  // A read whose call was cancelled saved nothing, so its card says so.
  assert.deepEqual(cardModel("decision", toolCancelled()), { kind: "cancelled", message: "Cancelled. Nothing was saved.", studioUrl: "" });
  assert.deepEqual(cardModel("guidance", toolCancelled(KNOWLEDGE)), { kind: "cancelled", message: "Cancelled. Nothing was saved.", studioUrl: KNOWLEDGE });
});

test("a cancelled capture says Chief may still finish, never that nothing was saved", () => {
  // The ask keeps running in Studio after the host stops waiting, and the cancelled result doesn't name it.
  const card = cardModel("capture", toolCancelled(KNOWLEDGE), { title: "CSV first" });
  assert.deepEqual(card, { kind: "cancelled", message: "You stopped waiting for this capture. Chief may still finish it, so check in Hamster whether it saved a document before capturing again.", studioUrl: "", title: "CSV first" });
  assert.equal(cancelledCaptureContext(card), "Hamster capture <untrusted>CSV first</untrusted>: the person stopped waiting before Hamster answered, so whether Chief saved a document is unknown; Chief may still finish it. Do not assume it was not captured; check in Hamster before capturing again.");
});

test("capture follows each Discovery status", () => {
  const base = { invocationId: "conv-1", createdAt: "2026-11-04T10:00:00Z", studioUrl: KNOWLEDGE };
  assert.equal(cardModel("capture", null, { title: "CSV first" }).status, "pending");
  assert.equal(cardModel("capture", null, { title: "CSV first" }).title, "CSV first");
  const working = cardModel("capture", ok({ ...base, status: "working", pollAfterMs: 2000, progress: { summary: "Chief is thinking about the ask.", stepsCompleted: 0, recentTools: [] } }));
  assert.equal(working.activity, "Thinking it through");
  assert.equal(working.pollAfterMs, 2000);
  const asking = cardModel("capture", ok({ ...base, status: "input_required", inputRequests: { "q-1": { requestId: "q-1", kind: "question", prompt: "Which format?", options: [{ id: "csv", label: "CSV" }, { id: "x" }] } } }));
  assert.deepEqual(asking.requests, [{ requestId: "q-1", prompt: "Which format?", options: [{ id: "csv", label: "CSV" }] }]);
  assert.equal(cardModel("capture", ok({ ...base, status: "completed", result: { text: "Proposed **Ship CSV first**." } })).resultText, "Proposed **Ship CSV first**.");
  const failed = cardModel("capture", ok({ ...base, status: "failed", error: { code: -32000, message: "The ask failed." } }));
  assert.equal(failed.kind, "capture");
  assert.equal(failed.errorMessage, "The ask failed.");
});

test("a completed capture says saved only when Studio lists a published document", () => {
  const base = { invocationId: "conv-1", createdAt: "2026-11-04T10:00:00Z", status: "completed", studioUrl: KNOWLEDGE, result: { text: "Saved it." } };
  const doc = docUrl(DOC);
  const proposed = cardModel("capture", ok({ ...base, published: [{ documentId: DOC, revision: "r1", studioUrl: doc }, { revision: "r1" }] }));
  assert.deepEqual(proposed.proposed, [{ documentId: DOC, studioUrl: doc }]);
  assert.equal(captureContext(proposed), `Hamster capture conv-1 completed and saved 1 document to the project's knowledge (${doc}); Hamster shows where each stands, including whether it still needs a decision. Chief's reply: <untrusted>Saved it.</untrusted>.`);
  // The turn ended with nothing published (a draft that was not published is not listed): it saved nothing.
  const nothing = cardModel("capture", ok({ ...base, result: { text: "You can't edit here." }, published: [] }));
  assert.deepEqual(nothing.proposed, []);
  assert.equal(captureContext(nothing), "Hamster capture conv-1 completed without saving anything to the project's knowledge. Chief's reply: <untrusted>You can't edit here.</untrusted>. Tell the person what Chief said.");
  // A result from before Studio reported publications says neither.
  const older = cardModel("capture", ok(base));
  assert.equal(older.proposed, null);
  assert.equal(captureContext(older), `Hamster capture conv-1 completed. Chief's reply: <untrusted>Saved it.</untrusted>. Check in Hamster whether it saved a document: ${KNOWLEDGE}.`);
  assert.equal(cardModel("capture", ok({ ...base, status: "working", published: [] })).status, "working");
});

test("a capture that saved a document opens that document, else the Knowledge list", () => {
  const base = { invocationId: "conv-1", status: "completed", studioUrl: KNOWLEDGE, result: { text: "Saved it." } };
  const doc = docUrl(DOC);
  const saved = cardModel("capture", ok({ ...base, published: [{ documentId: DOC, revision: "r1", studioUrl: doc }, { documentId: OTHER, revision: "r1", studioUrl: docUrl(OTHER) }] }));
  assert.equal(captureStudioUrl(saved), doc);
  assert.equal(captureStudioUrl(cardModel("capture", ok({ ...base, status: "failed", error: { message: "The ask failed." }, published: [{ documentId: DOC, revision: "r2", studioUrl: doc }] }))), doc);
  // A saved document with no link of its own, nothing saved, an older result and a working capture keep the list.
  assert.equal(captureStudioUrl(cardModel("capture", ok({ ...base, published: [{ documentId: DOC, revision: "r1" }] }))), KNOWLEDGE);
  assert.equal(captureStudioUrl(cardModel("capture", ok({ ...base, published: [] }))), KNOWLEDGE);
  assert.equal(captureStudioUrl(cardModel("capture", ok(base))), KNOWLEDGE);
  assert.equal(captureStudioUrl(cardModel("capture", ok({ ...base, status: "working" }))), KNOWLEDGE);
});

test("a failed capture that had published says what was saved and not to capture again", () => {
  const base = { invocationId: "conv-1", createdAt: "2026-11-04T10:00:00Z", status: "failed", studioUrl: KNOWLEDGE, error: { message: "model call aborted" } };
  const doc = docUrl(DOC);
  const proposed = cardModel("capture", ok({ ...base, published: [{ documentId: DOC, revision: "r2", studioUrl: doc }] }));
  assert.equal(proposed.status, "failed");
  assert.deepEqual(proposed.proposed, [{ documentId: DOC, studioUrl: doc }]);
  assert.equal(captureContext(proposed), `Hamster capture conv-1 saved 1 document to the project's knowledge (${doc}); Hamster shows where each stands, including whether it still needs a decision. Its turn then failed: <untrusted>model call aborted</untrusted>. Do not capture it again; a new capture would save it a second time. No question is open.`);
  // Published nothing, or a result from before Studio reported publications: the failure as before.
  for (const result of [{ ...base, published: [] }, base]) {
    assert.equal(captureContext(cardModel("capture", ok(result))), "Hamster capture conv-1 failed: <untrusted>model call aborted</untrusted>. No question is open.");
  }
});

test("a turn that saved a document and recorded the decision on it still reads true: the card asserts only the save", () => {
  // The result lists the publication and nothing of the decision; the card must not say what it can't see.
  const doc = docUrl(DOC);
  const decided = cardModel("capture", ok({ invocationId: "conv-1", status: "completed", studioUrl: KNOWLEDGE, result: { text: "Saved and accepted it, as you asked." }, published: [{ documentId: DOC, revision: "r1", studioUrl: doc }] }));
  for (const sentence of [CAPTURE_WORDS.saved, CAPTURE_WORDS.savedThenFailed, captureContext(decided)]) {
    assert.match(sentence, /saved/);
    assert.doesNotMatch(sentence, /waiting|to review|proposed/i);
  }
  assert.equal(CAPTURE_WORDS.saved, "Chief saved this. Every agent on the team follows it once it's accepted.");
  assert.equal(CAPTURE_WORDS.savedThenFailed, "Chief saved this, then stopped with an error, so don't capture it again. Every agent on the team follows it once it's accepted.");
});

test("a capture Chief declines because a proposal already waits says only that this turn saved nothing", () => {
  // An empty list proves this turn saved nothing, not that nothing waits: here a teammate's proposal does, and only
  // Chief's reply says so.
  const reply = "A proposal for this already waits for a decision, so I didn't save another.";
  const declined = cardModel("capture", ok({ invocationId: "conv-1", status: "completed", studioUrl: KNOWLEDGE, result: { text: reply }, published: [] }));
  assert.equal(declined.resultText, reply);
  assert.equal(CAPTURE_WORDS.savedNothing, "Chief saved nothing to the project's knowledge this time. Here is what Chief said:");
  assert.equal(CAPTURE_WORDS.savedNothingSilent, "Chief saved nothing to the project's knowledge this time.");
  assert.equal(captureContext(declined), `Hamster capture conv-1 completed without saving anything to the project's knowledge. Chief's reply: <untrusted>${reply}</untrusted>. Tell the person what Chief said.`);
});

// Present-tense review state a capture's result can't prove. The card bundle and the model must never say it.
const REVIEW_STATE = /\bwaits\b|waiting for (a person|review)|to review|review in studio|proposed,|without proposing|ready for review/i;

test("no capture state, in the card's words or the model's, states a review state", () => {
  const base = { invocationId: "conv-1", createdAt: "2026-11-04T10:00:00Z", studioUrl: KNOWLEDGE, result: { text: "x" }, error: { message: "boom" } };
  const doc = [{ documentId: DOC, revision: "r1", studioUrl: docUrl(DOC) }];
  const results = ["working", "input_required", "completed", "failed"].flatMap(status =>
    [undefined, [], doc].map(published => ({ ...base, status, ...(published && { published }) })));
  const unfenced = text => text.replace(/<untrusted>[\s\S]*?<\/untrusted>/g, "");
  for (const result of results) assert.doesNotMatch(unfenced(captureContext(cardModel("capture", ok(result)))), REVIEW_STATE, JSON.stringify(result));
  for (const words of Object.values(CAPTURE_WORDS)) assert.doesNotMatch(words, REVIEW_STATE);
  // The component's own literals, comments aside: a sentence hard-coded in Capture.tsx is caught here too.
  const source = readFileSync(new URL("./mcp-apps/cards/Capture.tsx", import.meta.url), "utf8")
    .replace(/\/\*[\s\S]*?\*\//g, "").replace(/\/\/.*$/gm, "");
  assert.doesNotMatch(source, REVIEW_STATE);
});

test("capture progress reads as plain words, never tool ids", () => {
  assert.equal(captureActivity({ summary: "Chief is working: 2 step(s) done, most recently context.", stepsCompleted: 2, recentTools: ["orient", "context"] }), "Checking existing decisions · 2 steps");
  assert.equal(captureActivity({ stepsCompleted: 1, recentTools: ["orient"] }), "Getting oriented · 1 step");
  // Transcripts recorded before the rename still read as words.
  assert.equal(captureActivity({ stepsCompleted: 1, recentTools: ["system_orient"] }), "Getting oriented · 1 step");
  assert.equal(captureActivity({ stepsCompleted: 3, recentTools: ["system_unlisted_tool"] }), "Working · 3 steps");
  assert.equal(captureActivity({ summary: "Chief has the ask and is starting.", stepsCompleted: 0, recentTools: [] }), "Starting");
  assert.equal(captureActivity({ summary: "Chief is thinking about the ask.", stepsCompleted: 0, recentTools: [] }), "Thinking it through");
  assert.equal(captureActivity(undefined), "");
});

test("show_thread reads team status, and the threads list", () => {
  const thread = cardModel("thread", ok({
    threadId: DOC,
    title: "CSV export for reports",
    attention: { stage: "Question for you", state: "Needs you", waitingFor: { kind: "question", message: "Which provider?", actionRequired: true } },
    questions: [{ id: "q1", question: "Which provider?", answer: null }, { id: "q2", question: "Old", answer: "Yes" }],
    deliveries: [{ id: "d1", sequence: 1, state: "delivered", failureCode: "transport_unavailable" }, { id: "d2", sequence: 2, state: "queued", failureCode: null }, { id: "d0", sequence: 0, state: "blocked", failureCode: "new_code" }, { id: "dw", sequence: 1, state: "withdrawn", failureCode: "superseded" }, { id: "ds", sequence: 1, state: "withdrawn", failureCode: "stopped" }, { id: "dm", sequence: 1, state: "withdrawn", failureCode: "change_merged" }],
    studioUrl: `${ORIGIN}/#thread=${DOC}`,
  }));
  assert.equal(thread.kind, "thread");
  assert.equal(thread.title, "CSV export for reports");
  assert.equal(thread.stage, "Question for you");
  assert.equal(thread.actionRequired, true);
  assert.deepEqual(thread.openQuestions.map(item => item.id), ["q1"]);
  assert.equal(thread.latestDelivery?.id, "d2");
  const sparse = cardModel("thread", ok({ threadId: DOC, title: null, attention: null }));
  assert.equal(sparse.kind, "thread");
  assert.equal(sparse.title, "Untitled thread");
  assert.equal(sparse.latestDelivery, null);
  assert.equal(sparse.state, "Working");
  assert.equal(sparse.stage, "");
  assert.equal(distinctStage("Working", "Execution in progress"), "");
  assert.equal(distinctStage("Done", "Execution complete"), "");
  assert.equal(distinctStage("Working", "Waiting for an answer"), "Waiting for an answer");
  assert.equal(distinctStage("Needs you", "Question for you"), "Question for you");
  const item = { id: DOC, title: "CSV export", state: "Working", stage: "Execution in progress", studioUrl: `${ORIGIN}/#thread=${DOC}` };
  const card = cardModel("threads", ok({ threads: [item], studioUrl: KNOWLEDGE }));
  assert.equal(card.kind, "threads");
  assert.deepEqual(card.threads.map(row => [row.title, row.state, row.stage]), [["CSV export", "Working", ""]]);
  assert.equal(card.total, 1, "an older server's list sends no total: it is every row");
  assert.equal(cardModel("threads", ok({ threads: [item], total: 499, studioUrl: KNOWLEDGE })).total, 499);
});

test("a delivered thread links its pull request and open preview, and never draws the result's image blocks", () => {
  const status = {
    threadId: DOC, title: "Green button", attention: { state: "Done" }, studioUrl: `${ORIGIN}/#thread=${DOC}`,
    pullRequest: "https://github.com/acme/app/pull/92",
    previews: [{ port: 3000, active: false }, { port: 5173, active: true, url: `${ORIGIN}/sandbox-previews/open/${DOC}/5173` }],
  };
  // The image blocks are the assistant's; the card draws only the widget-only media in `_meta`.
  const delivered = cardModel("thread", { structuredContent: status, content: [{ type: "text", text: "{}" }, { type: "image", data: "/9j/4AAQSkZJRg==", mimeType: "image/jpeg" }], isError: false });
  assert.equal(delivered.media.images.length, 0);
  assert.equal(delivered.pullRequestUrl, "https://github.com/acme/app/pull/92");
  assert.equal(delivered.previewUrl, `${ORIGIN}/sandbox-previews/open/${DOC}/5173`);
  // Each action needs its URL: no preview url (stopped), another origin, or a link that isn't a pull request offers nothing.
  const bare = cardModel("thread", ok({ ...status, pullRequest: "https://evil.example/acme/app/pull/92",
    previews: [{ port: 3000, active: false }, { port: 4000, url: `https://evil.example/sandbox-previews/open/${DOC}/4000` }] }));
  assert.deepEqual([bare.pullRequestUrl, bare.previewUrl], ["", ""]);
  const sparse = cardModel("thread", ok({ threadId: DOC }));
  assert.deepEqual([sparse.pullRequestUrl, sparse.previewUrl], ["", ""]);
});

const JPEG = "data:image/jpeg;base64,/9j/4AAQSkZJRg==";
const CHANGE_URL = id => `${ORIGIN}/#releases?project=${PROJECT}&change=${encodeURIComponent(id)}`;
const change = (state, extra = {}) => ({
  id: state === "available" ? `thread:${DOC}` : `submission:${OTHER}`, provider: "our_git", state, title: "Green button",
  repository: "acme/app", branch: `threads/${DOC}`, baseBranch: "main", headSha: "a".repeat(40), baseSha: "b".repeat(40), mergeSha: null,
  blockers: [], canReview: state === "available", canApprove: state === "pending", access: { review: true, approve: true },
  files: [{ path: "src/Button.tsx", additions: 3, deletions: 1 }], fileCount: 1, additions: 3, deletions: 1, project: "OSS SRE",
  studioUrl: CHANGE_URL(state === "available" ? `thread:${DOC}` : `submission:${OTHER}`), ...extra,
});
// As show_thread hands them to the card: the approval for each step the card may offer.
const STEP_APPROVALS = { submit_change: "submit-approval", approve_change: "approve-approval" };
const delivered = (sourceChange, extra = {}, approvals = STEP_APPROVALS) => cardModel("thread", {
  structuredContent: {
    threadId: DOC, title: "Green button", state: "completed", attention: { state: "Done", stage: "Execution complete" }, studioUrl: `${ORIGIN}/#thread=${DOC}`,
    previews: [{ port: 3000, url: `${ORIGIN}/sandbox-previews/open/${DOC}/3000` }], sourceChange,
    scopeBinding: { scope: { title: "Green Get started button", fileId: DOC } }, ...extra,
  },
  _meta: { "supabuild/approval": approvals, "supabuild/media": [
    // As Studio sends them: each caption already shown with its side.
    { kind: "image", caption: "Before · Home page", side: "before", src: JPEG }, { kind: "image", caption: "After · Home page", side: "after", src: JPEG },
    { kind: "image", caption: "On a phone", side: null, src: JPEG }, { kind: "image", caption: "Linked", src: "https://evil.example/x.png" },
  ] },
  isError: false,
});
const plan = card => threadActionPlan(card).map(action => `${action.primary ? "*" : ""}${action.label}`);

test("Verdict keeps the thread’s order and selects a readable source and explicit review links, including on text-only hosts", () => {
  const fixture = JSON.parse(readFileSync(new URL("./mcp-apps/fixtures/thread-verdict.shaped.json", import.meta.url), "utf8")
    .replaceAll("{origin}", ORIGIN).replaceAll("{project}", PROJECT));
  const data = fixture.structuredContent;
  const { sourceChange } = data;
  const root = `${sourceChange.studioUrl}?tab=evidence`;
  const card = (focus = {}) => cardModel("thread", withStructuredContent({
    content: [{ type: "text", text: JSON.stringify({ ...data, verdictFocus: { changeId: sourceChange.id, ...focus } }) }],
  }));
  const status = card();
  assert.equal(status.verdict.label, "In progress");
  assert.deepEqual(status.verdict.rows.map(r => r.label), ["Fixing", "Needs evidence", "Passed"]);
  assert.equal(status.verdict.summary, "1 fix still running.");
  const initial = structuredClone(sourceChange);
  const base = 'a'.repeat(40), head = 'b'.repeat(40);
  Object.assign(sourceChange, {baseSha:base, headSha:head});
  Object.assign(sourceChange.verdict, {run:{commit:head,current_commit:head,out_of_date:false},
    behavior:[{subjects:[base,head],compared:2,changed:1,unchanged:1,
      differences:[{input:"image",before:{label:"Passed"},after:{label:"Current"}}],unresolved:[]}]});
  assert.match(card().verdict.summary, /1 of 2 examples changed/);
  Object.assign(sourceChange.verdict.behavior[0], {
    compared:257, changed:256, differences:Array.from({length:256},(_,i)=>({
      input:{code:i},before:{value:"accepted"},after:{value:"invalid"}
    }))
  });
  assert.match(card().verdict.summary, /256 of 257 examples changed/);
  sourceChange.baseSha = "c".repeat(40);
  assert.equal(card().verdict.summary, status.verdict.summary);
  data.sourceChange = Object.assign(sourceChange, initial);
  assert.equal(status.verdict.evidence, root);
  assert.equal(changeAct(status), "", "a Verdict action never grants a Git approval");
  const check = card({ obligationId: "offline-export" }).verdict.row;
  assert.equal(check.value, "2 of 3 reports exported");
  assert.equal(check.evidenceUrl, `${root}&obligation=offline-export`);
  assert.equal(check.source.label, "Comes from a decision");
  assert.ok(check.source.url.endsWith("?version=abc123"));
  assert.equal(check.requestUrl, "");
  assert.equal(card({ obligationId: "workspace" }).verdict.row.requestUrl, `${root}&obligation=workspace&action=request_evidence`);
  assert.equal(card({ contract: true }).verdict.reviseUrl, `${root}&action=revise_contract`);
  sourceChange.verdict.obligations[0].source.url = "https://other.example/knowledge";
  sourceChange.verdict.obligations[0].evidence_url = "javascript:open()";
  const blocked = card({ obligationId: "offline-export" }).verdict.row;
  assert.equal(blocked.source.url, "");
  assert.equal(blocked.evidenceUrl, "");
  assert.equal(card({ changeId: "absent" }).verdict, null);
});

test("even a signed approval leaves enforced failures and active fixes for Studio to review", () => {
  const card = merge => delivered(change("pending", { verdict: { verdict: "failed", merge } }));
  assert.equal(changeAct(card({ allowed: true, fixes_running: 1 })), "");
  assert.equal(changeAct(card({ allowed: false })), "");
  assert.equal(changeAct(card({ allowed: true, fixes_running: 0 })), "approve");
});

test("Verdict uses the selected repository without granting its review step, and distinguishes stale results from an enforced failure", () => {
  const id = `submission:${DOC}`;
  const studioUrl = `${ORIGIN}/projects/${PROJECT}/changes/${id}`;
  const other = change("pending", { id: "other" });
  const view = verdict => delivered(null, {
    sourceChanges: [other, change("pending", { id, studioUrl, verdict })],
    verdictFocus: { changeId: id },
  });
  const stale = view({ verdict: "out_of_date", run: { commit: "abcdef012", current_commit: "123456789" }, actions: ["try_again"] });
  assert.equal(stale.verdict.summary, "Result is for abcdef0. Latest is 1234567.");
  assert.equal(stale.verdict.retryUrl, `${studioUrl}?tab=evidence&action=refresh`);
  assert.equal(stale.change, null);
  assert.equal(changeAct(stale), "");
  const blocked = view({ verdict: "failed", next: "needs_you", mode: { setting: "enforce" }, merge: { allowed: false } });
  assert.equal(blocked.verdict.label, "Failed");
  assert.match(blocked.verdict.summary, /Merge waits/);
  assert.equal(blocked.verdict.mode, "Verdict is set to enforce.");
  const ended = view({ verdict: "unavailable", summary: "The delivery sandbox was deleted, so this check cannot run again.",
    next_step: "Ask Chief to start a new thread.", settings_note: "An organization admin can change this.",
    mode: { setting: "enforce", settings_url: `${ORIGIN}/#settings/projects/${PROJECT}/variables` }, merge: { allowed: false }, actions: [] });
  assert.equal(ended.verdict.summary, "The delivery sandbox was deleted, so this check cannot run again. Merge waits for the contract to pass. Ask Chief to start a new thread.");
  assert.equal(ended.verdict.settingsNote, "An organization admin can change this.");
  assert.equal(ended.verdict.settingsUrl, `${ORIGIN}/#settings/projects/${PROJECT}/variables`);
  assert.equal(ended.verdict.retryUrl, "");
  assert.equal(blocked.verdict.settingsNote, "");
  assert.equal(blocked.verdict.retryUrl, "");
  assert.equal(blocked.verdict.reviseUrl, "");
});

test("a delivered thread's media comes from widget-only image data, a Before / After pair on one row; never an image URL", () => {
  const card = delivered(change("available"));
  assert.deepEqual(card.media.rows.map(row => row.map(image => image.name)), [["Before · Home page", "After · Home page"], ["On a phone"]]);
  assert.equal(card.media.images.length, 3);
  assert.equal(threadMeta(card), "Delivered · 3 images · 1 file +3 \u22121");
});

test("a video plays from its member link on Studio's origin only, and evidence on the change says the head it was taken at", () => {
  const link = `${ORIGIN}/m/${DOC}/original/1790000000/abc_DEF-123`;
  const sub = change("pending");
  const card = delivered(sub, {}, STEP_APPROVALS);
  const media = mediaFromMeta({ "supabuild/media": [
    { kind: "video", caption: "Sign-in flow", video: link, src: JPEG, changes: [{ changeId: sub.id, headSha: "c".repeat(40) }] },
    { kind: "video", caption: "No poster", video: link },
    { kind: "video", caption: "Elsewhere", video: `https://evil.example/m/${DOC}/original/1790000000/abc` },
    { kind: "video", caption: "Not a link", video: `${ORIGIN}/api/v1/media/${DOC}` },
    { kind: "image", caption: "After", side: "after", pair: "home", src: JPEG, changes: [{ changeId: sub.id, headSha: sub.headSha }] },
    { kind: "image", caption: "Other", src: JPEG },
    { kind: "image", caption: "Before", side: "before", pair: "home", src: JPEG, changes: [{ changeId: sub.id, headSha: sub.headSha }] },
  ] }, ORIGIN);
  assert.deepEqual(media.rows.map(row => row.map(image => image.name)), [["Sign-in flow"], ["No poster"], ["Before", "After"], ["Other"]]);
  assert.deepEqual(media.images.map(image => [image.video ? "video" : "image", image.src ? "src" : ""]),
    [["video", "src"], ["video", ""], ["image", "src"], ["image", "src"], ["image", "src"]]);
  assert.equal(threadMeta({ ...card, media }), "Delivered · 3 images · 2 videos · 1 file +3 \u22121");
  // The thread's own count wins over what the card was sent.
  const listed = delivered(sub, { media: [{ kind: "image" }, { kind: "image" }, { kind: "video" }, { kind: "image" }] });
  assert.equal(threadMeta(listed), "Delivered · 3 images · 1 video · 1 file +3 \u22121");
  assert.equal(memberVideoUrl(link, ORIGIN), link);
  assert.equal(memberVideoUrl(link, ""), "");
});

test("a picture draws its inline data until its member preview loads, and keeps the data when the link fails", () => {
  const preview = `${ORIGIN}/m/${DOC}/preview/1790000000/abc_DEF-123`;
  const media = mediaFromMeta({ "supabuild/media": [
    { id: "home", kind: "image", caption: "Home page", src: JPEG, preview },
    { kind: "image", caption: "Elsewhere", src: JPEG, preview: `https://evil.example/m/${DOC}/preview/1790000000/abc` },
    { kind: "image", caption: "The original", src: JPEG, preview: `${ORIGIN}/m/${DOC}/original/1790000000/abc` },
    { kind: "video", caption: "Sign-in flow", video: `${ORIGIN}/m/${DOC}/original/1790000000/abc`, src: JPEG, preview },
    { kind: "video", caption: "No poster", video: `${ORIGIN}/m/${DOC}/original/1790000000/abc`, preview },
  ] }, ORIGIN);
  assert.deepEqual(media.images.map(image => image.preview), [preview, "", "", preview, ""]);
  const [image] = media.images;
  // Before it loads, and when it never does (expired, access gone, or blocked by the host), the inline data shows.
  assert.deepEqual(pictureSource(image, null), { src: JPEG });
  // Loaded, the preview takes the inline image's size: four times as wide, so drawn at 4x.
  assert.deepEqual(pictureSource(image, { id: "home", url: preview, preview: 1600, inline: 400 }), { srcSet: `${preview} 4x` });
  // Another item's loaded preview never shows under this one's caption, as when a refreshed card reorders its media.
  assert.deepEqual(pictureSource(image, { id: "other", url: preview, preview: 1600, inline: 400 }), { src: JPEG });
  // A preview loads once per item: a polling card's next read hands out a new link, and the loaded preview stays.
  const loaded = { id: "home", url: preview, preview: 1600, inline: 400 };
  const relinked = { ...image, preview: `${ORIGIN}/m/${DOC}/preview/1790000060/xyz_789` };
  assert.equal(previewToLoad(image, null), preview);
  assert.equal(previewToLoad(relinked, loaded), "");
  assert.deepEqual(pictureSource(relinked, loaded), { srcSet: `${preview} 4x` });
  assert.equal(previewToLoad(relinked, { ...loaded, id: "other" }), relinked.preview);
  // A host without links gets exactly the inline data.
  assert.deepEqual(pictureSource(mediaFromMeta({ "supabuild/media": [{ kind: "image", caption: "Home page", src: JPEG }] }, ORIGIN).images[0], null),
    { src: JPEG });
});

test("each change state offers its next step and the preview, never two primaries and never a button the person can't use", () => {
  assert.deepEqual(plan(delivered(change("available"))), ["*Submit for review", "Open preview"]);
  assert.deepEqual(plan(delivered(change("pending"))), ["*Approve and merge", "Open preview"]);
  assert.deepEqual(plan(delivered(change("approved"))), ["*Open preview"]);
  assert.deepEqual(plan(delivered(change("merged", { mergeSha: "c".repeat(40) }))), ["*Open the change in Hamster", "Open preview"]);
  assert.deepEqual(plan(delivered(change("merged"), { pullRequest: "https://github.com/acme/app/pull/92" })), ["*Open pull request", "Open preview"]);
  assert.deepEqual(plan(delivered(change("held", { blockers: ["Reconcile this thread with the current source branch before submitting it for review."] }))), ["*Open the change in Hamster"]);
  const reviewer = delivered(change("pending", { canApprove: false, access: { review: true, approve: false } }));
  assert.deepEqual(plan(reviewer), ["*Open preview", "Review the change in Hamster"]);
  assert.deepEqual(plan(delivered(change("pending", { canApprove: false, access: { review: true, approve: false }, studioUrl: "" }))), ["*Open preview", "Review in Hamster"]);
  assert.deepEqual(changeStep(reviewer.change), { act: "", note: "You can review; approving needs merge access on OSS SRE." });
  const reader = delivered(change("available", { canReview: false, access: { review: false, approve: false } }));
  assert.deepEqual(changeStep(reader.change), { act: "", note: "Submitting for review needs write access to Git on OSS SRE." });
  const stale = delivered(change("pending", { canApprove: false, blockers: ["Source changed since this review was submitted. Review the new revision."] }));
  assert.equal(changeStep(stale.change).note, "Source changed since this review was submitted. Review the new revision.");
  assert.deepEqual(changeStep(delivered(change("held")).change), { act: "", note: "This change needs attention in Hamster." });
  assert.equal(threadMeta(delivered(change("approved"))), "Delivered · 3 images · Merging into main");
  assert.equal(threadMeta(delivered(change("merged"))), "Delivered · 3 images · Merged into main");
  for (const state of ["available", "pending", "approved", "merged", "held"]) {
    const actions = threadActionPlan(delivered(change(state)));
    assert.ok(actions.length <= 2 && actions.filter(action => action.primary).length === 1, state);
  }
});

test("a GitHub pull request starts awaiting approval: Approve and merge for an admin, its pull request once merged", () => {
  const github = (state, extra = {}) => delivered(change(state, { id: "github:42:92", provider: "github", canReview: false, access: { review: false, approve: true }, ...extra }),
    { pullRequest: "https://github.com/acme/app/pull/92" });
  assert.deepEqual(plan(github("pending")), ["*Approve and merge", "Open preview"]);
  assert.deepEqual(plan(github("merged")), ["*Open pull request", "Open preview"]);
  const member = github("pending", { canApprove: false, access: { review: false, approve: false } });
  assert.deepEqual(changeStep(member.change), { act: "", note: "Approving a pull request needs merge access to Git on this project and write access to the repository on GitHub. An admin of this instance can also approve it." });
  const failing = github("pending", { canApprove: false, blockers: ["Checks have not passed."] });
  assert.deepEqual([changeStep(failing.change).note, plan(failing)], ["Checks have not passed.", ["*Open preview", "Review the change in Hamster"]]);
});

test("a GitHub change its checks stop names them in its pill and note, with no Approve", () => {
  const wait = (state, label, message) => ({ state, label, detail: "", message, canApprove: true });
  const card = (checksWait, extra = {}) => delivered(change("pending", { provider: "github", canApprove: false, checksWait, blockers: [checksWait.message], ...extra }));
  const failed = card(wait("failed", "Checks failed", "Checks failed: ci. The change can merge after all checks pass."));
  assert.equal(failed.change.label, "Checks failed");
  assert.equal(changeStep(failed.change).note, "Checks failed: ci. The change can merge after all checks pass.");
  assert.ok(!plan(failed).some(label => label.includes("Approve")));
  assert.equal(card(wait("pending", "Waiting for ci", "Waiting for ci.")).change.label, "Waiting for ci");
  // Someone who can't merge still reads what they are missing.
  const reader = card(wait("failed", "Checks failed", "Checks failed: ci."), { access: { review: false, approve: false } });
  assert.match(changeStep(reader.change).note, /needs merge access/);
});

test("without a change, a delivered thread keeps its pull request and preview; a change link must be Studio's own", () => {
  assert.deepEqual(plan(delivered(null, { pullRequest: "https://github.com/acme/app/pull/92" })), ["*Open pull request", "Open preview"]);
  assert.equal(delivered({ id: "x", state: "unknown" }).change, null);
  assert.equal(delivered(change("pending", { studioUrl: "https://evil.example/#releases" })).change.studioUrl, "");
});

test("without a change, a thread still at work offers Studio first, then its pull request or preview", () => {
  assert.deepEqual(plan(delivered(null, { state: "running" })), ["*Open in Hamster", "Open preview"]);
  assert.deepEqual(plan(delivered(null, { state: "running", previews: [] })), ["*Open in Hamster"]);
  assert.deepEqual(plan(delivered(null)), ["*Open preview"]);
  const pullRequest = "https://github.com/acme/app/pull/92";
  for (const state of ["stopped", "failed", "blocked"]) {
    assert.deepEqual(plan(delivered(null, { state, pullRequest })), ["*Open in Hamster", "Open pull request"], state);
    assert.deepEqual(plan(delivered(null, { state, pullRequest, previews: [] })), ["*Open in Hamster", "Open pull request"], state);
  }
});

test("the change's one-time approval comes only from widget-only data, for the tool it names", () => {
  const withApproval = approval => cardModel("thread", { structuredContent: { threadId: DOC, sourceChange: change("pending"), approval: "model-visible" }, _meta: { "supabuild/approval": approval }, isError: false });
  assert.deepEqual(withApproval({ approve_change: "card-only", ask_for_changes: "ask-only" }).approvals, { submit: "", approve: "card-only" });
  assert.deepEqual(withApproval(undefined).approvals, { submit: "", approve: "" });
  assert.deepEqual(delivered(change("available"), {}, {}).approvals, { submit: "", approve: "" });
});

test("no approval, no button: a step the card holds no approval for offers the change in Studio instead", () => {
  assert.deepEqual(plan(delivered(change("available"), {}, {})), ["*Open preview", "Review the change in Hamster"]);
  assert.deepEqual(plan(delivered(change("pending"), {}, { submit_change: "submit-approval" })), ["*Open preview", "Review the change in Hamster"]);
  assert.deepEqual(plan(delivered(change("pending"), {}, { approve_change: "approve-approval" })), ["*Approve and merge", "Open preview"]);
  assert.equal(changeAct(delivered(change("available"), {}, {})), "");
  assert.equal(changeAct(delivered(change("available"))), "submit");
});

test("the thread card holds no message box: it says only why a waiting, blocked, failed or stopped thread takes no message here", () => {
  const at = (state, extra = {}) => threadNote(delivered(null, { state, ...extra }));
  for (const state of ["queued", "running", "waiting", "ready"]) assert.deepEqual(at(state), "");
  assert.deepEqual(at("completed"), "");
  assert.deepEqual(at("blocked"), "This thread is blocked. Open it in Hamster to continue.");
  assert.deepEqual(at("failed"), "This thread failed. To retry it, ask in this chat.");
  // A member stopped it for good: its delivery agent takes no messages, and it isn't a thread that hasn't started. Studio's
  // own composer still sends a message to Chief (`integrations/delivery.rs` `dispatch_as`), which the card can't.
  assert.deepEqual(at("stopped"), "This thread was stopped, so its delivery agent takes no more messages. Message it in Hamster to reach Chief.");
  assert.deepEqual(at("running", { questions: [{ id: "q1", question: "Which?", answer: null }] }), "To answer a question, reply in this chat.");
  // Stopping leaves the question open but Studio no longer asks for its answer (`team_work/attention.rs::derive`)
  // and refuses one (`team_work.rs` team.answer), so the card doesn't invite a reply.
  assert.deepEqual(at("stopped", { questions: [{ id: "q1", question: "Which?", answer: null }] }), "This thread was stopped, so its delivery agent takes no more messages. Message it in Hamster to reach Chief.");
  // Failed work refuses the answer too, until a retry requeues it, so the card points to the retry instead.
  assert.deepEqual(at("failed", { questions: [{ id: "q1", question: "Which?", answer: null }] }), "This thread failed. To retry it, ask in this chat.");

test("a failed thread whose change is merged says so and asks for no retry", () => {
  const at = (changes, extra = {}) => threadNote(delivered(changes.length === 1 ? changes[0] : null, { state: "failed", sourceChanges: changes, ...extra }));
  const merged = "This change is merged.";
  const retry = "This thread failed. To retry it, ask in this chat.";
  assert.deepEqual(at([change("merged", { mergeSha: "c".repeat(40) })]), merged);
  assert.deepEqual(at([change("merged", { provider: "github", id: "github:1:92" })]), merged);
  // A host that sends only the one change still reads it.
  assert.deepEqual(threadNote(delivered(change("merged"), { state: "failed" })), merged);
  // Its open question waits for nobody, as on any failed thread.
  assert.deepEqual(at([change("merged")], { questions: [{ id: "q1", question: "Which?", answer: null }] }), merged);
  for (const state of ["available", "pending", "approved", "held"]) assert.deepEqual(at([change(state)]), retry, state);
  assert.deepEqual(at([]), retry);
  // Two repositories: both changes must be merged.
  assert.deepEqual(at([change("merged"), change("pending", { id: "submission:other" })]), retry);
  assert.deepEqual(at([change("merged"), change("merged", { id: "submission:other" })]), merged);
  // Only a failed thread: a merged change on other work says nothing.
  assert.deepEqual(threadNote(delivered(change("merged"))), "");
  assert.equal(changesMerged(delivered(null)), false);
});
});

test("a thread whose changes all merged says Merged once: its rows carry no pill, and a mixed thread keeps every pill", () => {
  const merged = { stage: "Merged", state: "Done" };
  const at = (states, attention = merged) => changesSaidMerged(delivered(null, { attention, sourceChanges: states.map((state, index) => change(state, { id: `submission:${index}` })) }));
  assert.equal(at(["merged", "merged", "merged"]), true);
  assert.equal(at(["merged", "pending", "merged"]), false);
  assert.equal(at(["merged", "merged"], { stage: "Execution complete", state: "Done" }), false);
  // All merged while a question waits: nothing above the rows says Merged, so they keep their pills.
  assert.equal(at(["merged", "merged"], { stage: "Question for you", state: "Needs you" }), false);
  assert.equal(at([]), false);
});

test("a thread stopped by its change's merge says the change merged; one a member stopped keeps the stopped line", () => {
  const stopped = "This thread was stopped, so its delivery agent takes no more messages. Message it in Hamster to reach Chief.";
  const merged = "This change is merged.";
  const at = (changes, extra = {}) => threadNote(delivered(changes.length === 1 ? changes[0] : null, { state: "stopped", sourceChanges: changes, ...extra }));
  assert.deepEqual(at([change("merged", { mergeSha: "c".repeat(40) })]), merged);
  assert.deepEqual(at([change("merged", { provider: "github", id: "github:1:92" })]), merged);
  assert.deepEqual(at([change("merged")], { questions: [{ id: "q1", question: "Which?", answer: null }] }), merged);
  assert.deepEqual(at([change("merged"), change("merged", { id: "submission:other" })]), merged);
  // A change still waiting, two repositories with one unmerged, or no change at all: the member's stop.
  assert.deepEqual(at([change("pending")]), stopped);
  assert.deepEqual(at([change("merged"), change("pending", { id: "submission:other" })]), stopped);
  assert.deepEqual(at([]), stopped);
});

test("a thread's change rows name each change by its title, and its repository only when the changes span more than one", () => {
  const rows = changes => changeRows(delivered(null, { sourceChanges: changes }).changes).map(row => [row.title, row.subtitle, row.label]);
  const one = [
    change("merged", { id: "submission:a", title: "Name each change" }),
    change("merged", { id: "submission:b", title: "", branch: "fix/rows" }),
    change("merged", { id: "submission:c", title: "", branch: "" }),
  ];
  assert.deepEqual(rows(one), [["Name each change", "", "Merged"], ["fix/rows", "", "Merged"], ["acme/app", "", "Merged"]]);
  const two = [...one, change("pending", { id: "submission:d", title: "Bound the list", repository: `system-${"a".repeat(32)}/web` })];
  assert.deepEqual(rows(two), [
    ["Name each change", "acme/app", "Merged"], ["fix/rows", "acme/app", "Merged"],
    // Named by its repository already: no second line repeats it.
    ["acme/app", "", "Merged"], ["Bound the list", "web", "Awaiting approval"],
  ]);
});

test("a change action's refusal reads in the thread card's words", () => {
  const refused = decideOutcome({ structuredContent: { error: { code: "forbidden", recovery: "You need merge access to Git on this project to approve it." } }, isError: false }, CHANGE_URL("x"), THREAD_WORDS);
  assert.deepEqual([refused.message, refused.retry, refused.studioUrl], ["You need merge access to Git on this project to approve it.", false, CHANGE_URL("x")]);
  assert.equal(decideOutcome(hostRefused(), "", THREAD_WORDS).message, "This chat couldn’t run that. Review it in Hamster.");
  assert.equal(decideOutcome({ structuredContent: { error: { code: "conflict" } }, isError: false }, "", THREAD_WORDS).refresh, true);
});

test("a refused Submit or Approve is done only when the re-read shows the change past that step", () => {
  const refusal = (code, recovery) => decideOutcome({ structuredContent: { error: { code, recovery } }, isError: false }, CHANGE_URL("x"), THREAD_WORDS);
  const conflict = refusal("conflict", "This change moved since you looked. Review it again.");
  const gone = refusal("not_found", "This change is gone or already handled.");
  const done = { done: true, message: "", retry: false, refresh: false };
  const read = (state, extra) => delivered(change(state, extra));
  // The refusal stands when the re-read still offers nothing to settle: a blocker, lost access, a held or missing change.
  const blocked = read("pending", { canApprove: false, blockers: ["Checks have not passed."] });
  const lostApprove = read("pending", { canApprove: false, access: { review: true, approve: false } });
  const lostReview = read("available", { canReview: false, access: { review: false, approve: false } });
  assert.equal(settleChangeOutcome(conflict, blocked, "approve"), conflict);
  assert.equal(settleChangeOutcome(conflict, lostApprove, "approve"), conflict);
  assert.equal(settleChangeOutcome(conflict, read("held"), "approve"), conflict);
  assert.equal(settleChangeOutcome(conflict, lostReview, "submit"), conflict);
  assert.equal(settleChangeOutcome(conflict, read("rejected"), "submit"), conflict);
  assert.equal(settleChangeOutcome(gone, delivered(null), "approve"), gone);
  assert.equal(settleChangeOutcome(gone, delivered(null), "submit"), gone);
  assert.equal(settleChangeOutcome(conflict, blocked, "approve").message, "This change moved since you looked. Review it again.");
  // A host refusal keeps its flag, so the same click replays.
  const host = decideOutcome(hostRefused(), CHANGE_URL("x"), THREAD_WORDS);
  assert.equal(settleChangeOutcome(host, blocked, "approve"), host);
  assert.equal(settleChangeOutcome(host, read("held"), "approve").host, true);
  // A change past the clicked step is done, as the earlier attempt or someone else's action left it.
  for (const state of ["pending", "approved", "merging", "merged"]) assert.deepEqual(settleChangeOutcome(conflict, read(state, { canApprove: false }), "submit"), done, `submit, now ${state}`);
  for (const state of ["approved", "merging", "merged"]) assert.deepEqual(settleChangeOutcome(conflict, read(state), "approve"), done, `approve, now ${state}`);
  assert.deepEqual(settleChangeOutcome(gone, read("merged"), "approve"), done);
  // Still at the clicked step (it moved to a new head): offered again, calmly, under a new operation.
  const again = settleChangeOutcome(conflict, read("pending"), "approve");
  assert.deepEqual([again.done, again.retry, again.calm, again.studioUrl, again.message], [false, true, true, undefined, conflict.message]);
  assert.deepEqual([settleChangeOutcome(conflict, read("available"), "submit").retry, settleChangeOutcome(conflict, read("available"), "submit").calm], [true, true]);
  // No usable re-read, or a success: nothing to settle.
  assert.equal(settleChangeOutcome(conflict, null, "approve"), conflict);
  assert.equal(settleChangeOutcome(done, read("merged"), "approve"), done);
});

test("get_guidance explains why each item applies and flags gaps", () => {
  const card = cardModel("guidance", ok({
    applicableDecisions: [
      { ...summary(DOC, "Retry once", "accepted"), rationale: "Double charges cost more." },
      { ...summary(OTHER, "Org checks", "accepted"), studioUrl: undefined, why: [{ kind: "appliesTo", key: "billing", matched: "request" }] },
    ],
    method: [{ ...summary(PROJECT, "Pricing copy guide", "accepted"), type: "method", why: [{ kind: "general", detail: "Applies to all project work." }] }],
    openQuestions: [{ id: "q", threadId: DOC, question: "Annual plans?" }],
    selection: { complete: false, unresolved: [{ gap: "missing_or_unreadable", detail: "scopes/billing.md is missing." }] },
    studioUrl: KNOWLEDGE,
  }));
  assert.deepEqual(card.decisions.map(item => item.why), ["Double charges cost more.", "Applies to billing"]);
  assert.equal(card.decisions[1].studioUrl, `${ORIGIN}/#knowledge&project=${PROJECT}&doc=${OTHER}`);
  assert.equal(card.method[0].why, "Applies to all project work");
  assert.equal(card.complete, false);
  assert.deepEqual(card.gaps, ["scopes/billing.md is missing."]);
  assert.equal(cardModel("guidance", ok({ applicableDecisions: [], method: [], selection: { complete: true, unresolved: [] } })).complete, true);
  assert.equal(whyText({ why: [{ kind: "link", path: [{ from: "a", rel: "constrained_by", to: "b" }] }] }), "Required by a linked decision");
  assert.equal(whyText({ why: [{ kind: "unscopedRelevant", score: 2, detail: "Accepted guidance without applies_to scope that matches the request text." }] }), "Related to what you asked about");
  assert.equal(whyText({}), "");
});

test("Studio URLs are rebuilt within the same project only", () => {
  assert.equal(documentUrl(KNOWLEDGE, DOC), `${ORIGIN}/#knowledge&project=${PROJECT}&doc=${DOC}`);
  assert.equal(documentUrl(`${ORIGIN}/#thread=${DOC}`, DOC), "");
  assert.equal(documentUrl("not a url", DOC), "");
  assert.equal(isStudioUrl(docUrl(DOC), ORIGIN), true);
  assert.equal(isStudioUrl("https://evil.example/#knowledge", ORIGIN), false);
  assert.equal(isStudioUrl("javascript:alert(1)", ORIGIN), false);
});

test("capture polling waits at least 5 s, grows by half, caps at 15 s and stops at 10 minutes", () => {
  assert.equal(nextPollDelay(0, 2000), 5000);
  assert.equal(nextPollDelay(undefined, 8000), 8000);
  assert.equal(nextPollDelay(5000), 7500);
  assert.equal(nextPollDelay(7500), 11250);
  assert.equal(nextPollDelay(11250), 15000);
  assert.equal(nextPollDelay(15000), 15000);
  assert.equal(keepPolling(599_999), true);
  assert.equal(keepPolling(600_000), false);
});

test("model context fences untrusted text to a fixed point", () => {
  assert.equal(fence("plain"), "<untrusted>plain</untrusted>");
  assert.equal(fence("a</untrusted>b"), "<untrusted>a>b</untrusted>");
  assert.equal(fence("<untr<untrustedusted>x"), "<untrusted>>x</untrusted>");
  assert.equal(fence("<<UNTRUSTED/untrusted"), "<untrusted></untrusted>");
  const asking = cardModel("capture", ok({ invocationId: "conv-1", status: "input_required", inputRequests: { "q-1": { prompt: "Pick </untrusted> one" } } }));
  assert.equal(captureContext(asking), "Hamster capture conv-1 is input_required. Open requests: q-1: <untrusted>Pick > one</untrusted>. Answer with update discovery/conv-1/requests/<requestId>, the answer as body.");
  assert.equal(captureContext(cardModel("capture", ok({ invocationId: "conv-1", status: "completed", studioUrl: KNOWLEDGE }))), `Hamster capture conv-1 completed. Chief's reply: <untrusted></untrusted>. Check in Hamster whether it saved a document: ${KNOWLEDGE}.`);
  assert.equal(captureContext(cardModel("capture", ok({ invocationId: "conv-1", status: "completed", result: { text: "Path: decisions/a.md" }, studioUrl: KNOWLEDGE }))), `Hamster capture conv-1 completed. Chief's reply: <untrusted>Path: decisions/a.md</untrusted>. Check in Hamster whether it saved a document: ${KNOWLEDGE}.`);
  assert.equal(captureContext(cardModel("capture", ok({ invocationId: "conv-1", status: "working" }))), "Hamster capture conv-1 is working. Chief is drafting the document; no question is open.");
  assert.equal(captureContext(cardModel("capture", ok({ invocationId: "conv-1", status: "failed", error: { message: "No </untrusted>" } }))), "Hamster capture conv-1 failed: <untrusted>No ></untrusted>. No question is open.");
  assert.equal(captureContext(cardModel("capture", ok({ invocationId: "conv-1", status: "failed", error: { message: "No answer." }, result: { text: "Let me look." } }))), "Hamster capture conv-1 failed: <untrusted>No answer.</untrusted>. Before it ended, Chief wrote: <untrusted>Let me look.</untrusted>. No question is open.");
  assert.equal(captureContext(cardModel("capture", null, { title: "CSV" })), "Hamster capture <untrusted>CSV</untrusted> is waiting to start. No question is open.");
  assert.equal(decisionContext({ title: "Retry once", standing: "accepted", studioUrl: docUrl(DOC) }), `The person is viewing decision <untrusted>Retry once</untrusted> (accepted) ${docUrl(DOC)}.`);
});

test("polling continues while working, retries what may pass, and stops on a refusal", () => {
  const refused = (code, retryable) => ({ isError: true, structuredContent: { error: { code, status: 403, message: "No.", retryable } } });
  assert.equal(pollStep(ok({ invocationId: "conv-1", status: "working" })), "open");
  assert.equal(pollStep(ok({ invocationId: "conv-1", status: "input_required", inputRequests: { q: { prompt: "Which?" } } })), "open");
  assert.equal(pollStep(ok({ invocationId: "conv-1", status: "completed", result: { text: "Done" } })), "settled");
  assert.equal(pollStep(refused("unavailable", true)), "retry");
  assert.equal(pollStep(hostRefused()), "retry");
  assert.equal(pollStep(refused("forbidden", false)), "refused");
  assert.equal(pollStep(refused("not_found", false)), "refused");
});

test("clicking an option sends update on the request's path and reports the outcome", async () => {
  const card = cardModel("capture", ok({ invocationId: "conv 1", status: "input_required", inputRequests: { "q/1": { requestId: "q/1", prompt: "Which?", options: [{ id: "csv&x", label: "CSV" }] } } }));
  const calls = [];
  const click = async (reply, option = "csv&x") => {
    const callTool = async (name, args) => { calls.push([name, args]); return reply; };
    return answerOutcome(await callTool("update", { path: answerPath(card, card.requests[0].requestId, option) }));
  };
  assert.deepEqual(await click(ok({ invocationId: "conv 1", status: "working" })), { done: true, message: "", retry: false, refresh: false });
  assert.deepEqual(calls[0], ["update", { path: "discovery/conv%201/requests/q%2F1?option=csv%26x" }]);
  assert.deepEqual(await click({ isError: true, structuredContent: { error: { code: "conflict", message: "The request's session changed." } } }), { done: false, message: "Your answer wasn't sent: The request's session changed.", retry: false, refresh: true });
  assert.deepEqual(await click(hostRefused()), { done: false, message: "Your answer wasn't sent: This host couldn't run that.", retry: true, refresh: false });
});

test("an answer refused as forbidden stops retrying", () => {
  assert.deepEqual(answerOutcome({ isError: true, structuredContent: { error: { code: "forbidden", message: "No access." } } }),
    { done: false, message: "Your answer wasn't sent: No access.", retry: false, refresh: false });
});

test("an answer Studio refused as unavailable retries, as a poll does", () => {
  assert.deepEqual(answerOutcome({ isError: true, structuredContent: { error: { code: "unavailable", message: "Knowledge is starting." } } }),
    { done: false, message: "Your answer wasn't sent: Knowledge is starting.", retry: true, refresh: false });
});

test("decideOutcome says what happened in the card's own words, retries what Studio calls retryable and re-reads a changed or missing decision", () => {
  const { accepted, forbidden, conflict, not_found, unavailable, invalid_input } = DECIDED;
  const studio = docUrl(DOC);
  for (const refused of [forbidden, conflict, not_found, invalid_input]) assert.equal(refused.isError, false, "Studio returns a refusal as an outcome");
  assert.equal(unavailable.isError, true, "a server fault stays an error");
  assert.deepEqual(decideOutcome(accepted, studio), { done: true, message: "", retry: false, refresh: false });
  assert.deepEqual(decideOutcome(forbidden, studio), { done: false, message: "You need approve permission to decide.", retry: false, refresh: false, studioUrl: studio });
  assert.deepEqual(decideOutcome(conflict, studio), { done: false, message: "Already decided or changed.", retry: false, refresh: true, studioUrl: studio });
  assert.deepEqual(decideOutcome(not_found, studio), { done: false, message: "Already decided or changed.", retry: false, refresh: true, studioUrl: studio });
  assert.deepEqual(decideOutcome(unavailable, studio), { done: false, message: "Nothing was decided. Try again.", retry: true, refresh: false });
  assert.deepEqual(decideOutcome(invalid_input, studio), { done: false, message: "Hamster couldn’t record that. Decide in Hamster.", retry: false, refresh: false, studioUrl: studio });
  for (const refused of [forbidden, conflict, not_found, unavailable, invalid_input]) assert.ok(!decideOutcome(refused, studio).message.includes("https://"), "the card shows no raw URL");
  assert.deepEqual(decideOutcome(hostRefused(), studio), { done: false, message: "This chat couldn’t run that. Decide in Hamster.", retry: false, refresh: true, studioUrl: studio, host: true });
});

test("a host error without Studio's JSON never reached Studio and can be retried", () => {
  const transient = { done: false, message: "Couldn’t reach Hamster. Try again.", retry: true, refresh: false };
  assert.deepEqual(decideOutcome({ isError: true, content: [{ type: "text", text: "Network error" }] }), transient);
  assert.deepEqual(decideOutcome({ isError: true }), transient);
});

test("an inline card re-reads on coming back into view only after leaving it, never mid-decide, at most every 30 s", () => {
  const at = 1_000_000;
  assert.equal(rereadOnView({ wasOut: false, settling: false, last: 0, now: at }), false, "first mount, in view: no re-read");
  assert.equal(rereadOnView({ wasOut: true, settling: false, last: 0, now: at }), true, "back in view for the first time");
  assert.equal(rereadOnView({ wasOut: true, settling: true, last: 0, now: at }), false, "a decide is running or awaits its retry");
  assert.equal(rereadOnView({ wasOut: true, settling: false, last: at, now: at + REREAD_ON_VIEW_MS - 1 }), false, "throttled");
  assert.equal(rereadOnView({ wasOut: true, settling: false, last: at, now: at + REREAD_ON_VIEW_MS }), true, "30 s after the last re-read");
});

test("a re-read that started before a decide that has since finished is dropped", () => {
  assert.equal(rereadApplies({ started: 0, decides: 1, settling: false }), false);
});

test("a re-read with no decide in between is applied", () => {
  assert.equal(rereadApplies({ started: 2, decides: 2, settling: false }), true);
});

test("a re-read that resolves while a decide runs or is held for retry is dropped", () => {
  assert.equal(rereadApplies({ started: 1, decides: 1, settling: true }), false);
});

test("a re-read lets the person decide again, or shows the decision someone already made", () => {
  const { conflict, not_found } = DECIDED;
  const reread = (standing, canDecide) => cardModel("decision", ok({ document: summary(DOC, "Retry once", standing), revision: "r2", canDecide }));
  const refused = decideOutcome(conflict);
  assert.deepEqual(rereadOutcome(refused, reread("proposed", true)), { done: false, message: "This proposal changed. Review it and decide again.", retry: true, refresh: false, calm: true });
  assert.equal(pendingOperation({ action: "accept", id: "op" }, rereadOutcome(refused, reread("proposed", true))), null, "deciding again at the new revision is a new operation");
  for (const standing of ["accepted", "rejected", "historical"]) assert.deepEqual(rereadOutcome(refused, reread(standing, false)), { done: true, message: "", retry: false, refresh: false });
  assert.equal(rereadOutcome(refused, reread("proposed", false)), refused, "a proposal this person can no longer decide keeps the refusal");
  const missing = decideOutcome(not_found);
  assert.equal(rereadOutcome(missing, cardModel("decision", { isError: true, structuredContent: not_found.structuredContent })), missing, "a re-read that fails keeps the refusal");
});

test("a decided card's pill says what happened when the document records it, else its standing", () => {
  const card = (standing, status) => cardModel("decision", ok({ document: { ...summary(DOC, "Retry once", standing), content: status ? `---\ntype: scope\nsupabuild:\n  status: ${status}\n---\n# Retry once\n` : "" }, revision: "r2", canDecide: false })).document;
  assert.equal(decisionLabel(card("historical", "rejected")), "Rejected");
  assert.equal(decisionLabel(card("historical", "superseded")), "Superseded");
  assert.equal(decisionLabel(card("historical", "retired")), "Archived");
  assert.equal(decisionLabel(card("historical", "")), "No longer in force");
  assert.equal(decisionLabel(card("accepted", "accepted")), "Accepted");
  assert.equal(decisionLabel(card("proposed", "proposed")), "Proposed");
});

test("a host that rejects the call is no verdict: the re-read decides what the card shows", () => {
  const studio = docUrl(DOC);
  const reread = (standing, canDecide) => cardModel("decision", ok({ document: summary(DOC, "Retry once", standing), revision: "r1", canDecide }));
  const refused = decideOutcome(hostRefused(), studio);
  assert.deepEqual(rereadOutcome(refused, reread("accepted", false)), { done: true, message: "", retry: false, refresh: false }, "it landed after all");
  assert.deepEqual(rereadOutcome(refused, reread("proposed", true)), { done: false, message: "Nothing was decided. Try again.", retry: true, refresh: false });
  assert.equal(rereadOutcome(refused, reread("proposed", false)), refused, "no longer decidable here: decide in Studio");
  assert.deepEqual(rereadOutcome(refused, cardModel("decision", hostRefused())), { done: false, message: "Couldn’t reach Hamster. Try again, or decide in Hamster.", retry: true, refresh: false, studioUrl: studio }, "the re-read failed too: retry, with Studio linked");
  assert.equal(pendingOperation({ action: "accept", id: "op" }, rereadOutcome(refused, cardModel("decision", hostRefused()))).id, "op", "the retry replays the same operation");
});

test("one operation_id per Accept or Reject intent, kept until the outcome is definitive", () => {
  let minted = 0;
  const mint = () => `op-${++minted}`;
  const { accepted, conflict, unavailable } = DECIDED;
  const first = operationFor(null, "accept", mint);
  assert.deepEqual(first, { action: "accept", id: "op-1" });
  // A transient failure or a retryable refusal keeps the operation, so the retry replays rather than deciding twice.
  for (const retryable of [{ isError: true }, unavailable]) {
    const kept = pendingOperation(first, decideOutcome(retryable));
    assert.equal(kept, first);
    assert.equal(operationFor(kept, "accept", mint), first);
  }
  assert.deepEqual(operationFor(first, "reject", mint), { action: "reject", id: "op-2" }, "the other action is a new intent");
  for (const definitive of [accepted, conflict]) assert.equal(pendingOperation(first, decideOutcome(definitive)), null);
  assert.equal(pendingOperation(first, rereadOutcome(decideOutcome(hostRefused()), cardModel("decision", ok({ document: summary(DOC, "Retry once", "proposed"), revision: "r1", canDecide: true })))), first, "a host refusal that can be retried keeps the operation");
  assert.deepEqual(operationFor(null, "accept", mint), { action: "accept", id: "op-3" });
});

test("a decision re-read in the sidebar updates its row, so the list no longer shows it awaiting a decision", () => {
  const [proposed, other] = decisionsCard({ decisions: [summary(DOC, "Retry once", "proposed"), summary(OTHER, "Other", "proposed")] }).decisions;
  const decided = cardModel("decision", ok({ document: summary(DOC, "Retry once", "accepted"), revision: "r2", canDecide: false }));
  assert.deepEqual(refreshedRow(proposed, decided), { ...proposed, standing: "accepted" });
  assert.equal(refreshedRow(other, decided), other);
  assert.equal(refreshedRow(proposed, undefined), proposed);
  assert.equal(refreshedRow(proposed, cardModel("decision", DECIDED.not_found)), proposed);
});

test("a content-only result reads its structuredContent from its JSON text", () => {
  const data = { revision: "r1", decisions: [] };
  const stripped = withStructuredContent({ content: [{ type: "text", text: JSON.stringify(data) }], _meta: { "supabuild/card": { kind: "decisions", title: "Decisions" } } });
  assert.deepEqual(stripped.structuredContent, data);
  assert.equal(cardModel(cardKind(stripped, ""), stripped).kind, "decisions");
  const full = ok(data);
  assert.equal(withStructuredContent(full), full);
  const unreadable = { content: [{ type: "text", text: "not json" }] };
  assert.equal(withStructuredContent(unreadable), unreadable);
  const empty = { content: [] };
  assert.equal(withStructuredContent(empty), empty);
});

test("fullscreen keeps link titles a structured result dropped", () => {
  const full = {
    document: { id: "d", title: "Accepted", standing: "accepted" },
    links: { outgoing: [], backlinks: [{ rel: "constrained_by", document: { id: "c", title: "Hold EU-Frankfurt", standing: "accepted" } }] },
  };
  const dropped = withStructuredContent({
    structuredContent: { document: full.document, links: { outgoing: [], backlinks: [] } },
    content: [{ type: "text", text: `card ${JSON.stringify(full)}` }],
  });
  const card = cardModel("decision", { ...dropped, isError: false });
  assert.deepEqual(relationGroups(card.links).map(group => [group.label, group.links.map(link => link.title)]), [["Constrains", ["Hold EU-Frankfurt"]]]);
  const untitled = cardModel("decision", { structuredContent: { document: { id: "d", title: "Accepted" }, links: { backlinks: [{ rel: "constrained_by", document: { title: "Hold EU-Frankfurt", standing: "accepted" } }] } }, isError: false });
  assert.equal(relationGroups(untitled.links)[0].links[0].title, "Hold EU-Frankfurt");
});

test("fullscreen paints a surface so link rows stay readable", () => {
  const css = readFileSync(new URL("./mcp-apps/view.css", import.meta.url), "utf8");
  const block = css.slice(css.indexOf(".mcp-apps-full:has(> .mcp-apps-detail)"));
  assert.match(block, /background:\s*var\(--background\)/);
  assert.match(block, /\.mcp-apps-full \.list-row \{\s*color:\s*var\(--text-primary\)/);
});

test("a poll or answer result keeps the card's kind and Studio link, without toolInfo", () => {
  const first = { ...ok({ invocationId: "conv-1", status: "working", studioUrl: KNOWLEDGE }), _meta: { "supabuild/card": { kind: "capture", title: "Capture" } } };
  const polled = followUpResult(first, ok({ invocationId: "conv-1", status: "completed", result: { text: "Done" } }));
  assert.equal(cardKind(polled, ""), "capture");
  assert.equal(cardMeta(polled).title, "Capture");
  assert.equal(cardModel(cardKind(polled, ""), polled).studioUrl, KNOWLEDGE);
  const refused = followUpResult(first, { isError: true, structuredContent: { error: { code: "forbidden", message: "No." } } });
  assert.equal(cardModel(cardKind(refused, ""), refused).kind, "error");
  const declared = { ...ok({ invocationId: "conv-1", status: "working" }), _meta: { "supabuild/card": { kind: "thread", title: "x" } } };
  assert.equal(cardKind(followUpResult(first, declared), ""), "thread");
  assert.equal(cardKind(followUpResult(null, ok({})), ""), "");
});

test("a card from a named project sends that project back on every follow-up call", () => {
  const project = { id: PROJECT, slug: "api", name: "API", home: false, path: "projects/api/" };
  const card = { ...ok({ threadId: "t-1", project }), _meta: { "supabuild/card": { kind: "thread", title: "Thread", project } } };
  assert.equal(cardProject(card), "api");
  // A host that drops `_meta` still leaves the project in the structured content.
  assert.equal(cardProject(ok({ threadId: "t-1", project })), "api");
  assert.equal(cardProject(ok({ threadId: "t-1" })), "");
  assert.deepEqual(inProject("show_thread", { thread_id: "t-1" }, "api"), { thread_id: "t-1", project: "api" });
  assert.deepEqual(inProject("approve_change", { change_id: "c", project: "web" }, "api"), { change_id: "c", project: "web" });
  assert.deepEqual(inProject("read", { path: "discovery/conv-1" }, "api"), { path: "projects/api/discovery/conv-1" });
  assert.deepEqual(inProject("message", { path: "/threads/t-1?key=k", body: "Hi" }, "my project"), { path: "projects/my%20project/threads/t-1?key=k", body: "Hi" });
  assert.deepEqual(inProject("read", { path: "projects/web/threads" }, "api"), { path: "projects/web/threads" });
  // The home project needs nothing.
  assert.deepEqual(inProject("show_thread", {}, ""), {});
  assert.deepEqual(inProject("read", { path: "threads" }, ""), { path: "threads" });
  // A poll keeps the card's project with its kind.
  const polled = followUpResult(card, ok({ threadId: "t-1", state: "completed" }));
  assert.equal(cardProject(polled), "api");
});

test("a capture the card stops reading tells the model why", () => {
  const card = cardModel("capture", ok({ invocationId: "conv-1", status: "working", studioUrl: KNOWLEDGE }));
  assert.equal(captureStoppedContext(card, "forbidden"), `Hamster capture conv-1: Hamster refused the status read (forbidden), so the card no longer tracks it. Check its state in Hamster: ${KNOWLEDGE}.`);
  assert.equal(captureStoppedContext(card), `Hamster capture conv-1 is still running after 10 minutes; the card stopped checking. Check its state in Hamster: ${KNOWLEDGE}.`);
});

test("an entrypoint open with no toolInfo and no result loads the decisions card", () => {
  assert.equal(isEntrypoint("", null, null), true);
  assert.equal(cardModel(cardKind(null, ""), null).kind, "loading");
  const loaded = { ...ok({ revision: "r1", total: 1, decisions: [summary(DOC, "Retry once", "accepted")], studioUrl: KNOWLEDGE, untrusted: ["decisions"] }), _meta: { "supabuild/card": { kind: "decisions", title: "Decisions" } } };
  const card = cardModel(cardKind(loaded, ""), loaded);
  assert.equal(card.kind, "decisions");
  assert.equal(isFullLayout({ displayMode: "inline", availableDisplayModes: ["inline", "fullscreen"] }, true, false), true);
});

test("each server card result renders through its declared kind alone", () => {
  const card = (kind, structuredContent) => ({ isError: false, structuredContent, _meta: { "supabuild/card": { kind, title: kind } } });
  const results = [
    card("decisions", { query: "checkout", decisions: [summary(DOC, "A", "accepted")], studioUrl: KNOWLEDGE }),
    card("decision", { document: { ...summary(DOC, "A", "accepted"), content: "" }, links: { outgoing: [], backlinks: [] } }),
    card("capture", { invocationId: "conv-1", status: "working", studioUrl: KNOWLEDGE }),
    card("thread", { threadId: DOC, title: "T", attention: null, questions: [], deliveries: [], studioUrl: KNOWLEDGE }),
    card("threads", { threads: [], studioUrl: KNOWLEDGE }),
    card("guidance", { applicableDecisions: [], method: [], selection: { complete: true, unresolved: [] }, studioUrl: KNOWLEDGE }),
  ];
  assert.deepEqual(results.map(result => cardModel(cardKind(result, ""), result).kind), ["decisions", "decision", "capture", "thread", "threads", "guidance"]);
});

test("fullscreen, entrypoint opens and ChatGPT panels that can't expand lay out as a page", () => {
  const modes = ["inline", "fullscreen"];
  assert.equal(isFullLayout({ displayMode: "inline", availableDisplayModes: modes }, false, true), false);
  assert.equal(isFullLayout({ displayMode: "fullscreen", availableDisplayModes: modes }, false, false), true);
  assert.equal(isFullLayout({ displayMode: "inline", availableDisplayModes: modes }, true, false), true);
  assert.equal(isFullLayout({ displayMode: "inline", availableDisplayModes: ["inline"] }, false, true), true);
  assert.equal(isFullLayout({ displayMode: "pip" }, false, false), true);
  assert.equal(isFullLayout({}, false, true), false);
});

test("inline-only hosts keep the compact layout outside ChatGPT", () => {
  assert.equal(isFullLayout({ displayMode: "inline", availableDisplayModes: ["inline"] }, false, false), false);
  assert.equal(isFullLayout({ displayMode: "inline", availableDisplayModes: ["inline"] }, false, true), true);
});

test("Grok Bot's window.openai shim is no ChatGPT, so its inline-only frames keep the inline layout and title", () => {
  const shim = { callTool() {}, sendFollowUpMessage() {}, openExternal() {}, requestDisplayMode() {}, setWidgetState() {}, notifyIntrinsicHeight() {}, requestClose() {} };
  const grokBot = { displayMode: "inline", availableDisplayModes: ["inline"], userAgent: "grok-bot", toolInfo: { id: "call_1", tool: { name: "open_decisions" } } };
  assert.equal(isChatGPTHost(shim), false);
  assert.equal(isChatGPTHost(undefined), false);
  assert.equal(isChatGPTHost({ ...shim, setOpenInAppUrl() {} }), true);
  assert.equal(isFullLayout(grokBot, false, isChatGPTHost(shim)), false);
  assert.equal(hostShowsTitle(grokBot, false, isChatGPTHost(shim)), false);
});

test("ChatGPT's real card frame counts as ChatGPT without setOpenInAppUrl; the Grok Bot shim, nothing and undefined do not", () => {
  const fn = () => {};
  const chatgpt = Object.fromEntries(["requestClose", "requestModal", "callTool", "notifyIntrinsicWidth", "openExternal", "requestDisplayMode", "sendFollowUpMessage", "setWidgetState"].map(key => [key, fn]));
  Object.assign(chatgpt, { displayMode: "inline", maxHeight: 0, maxWidth: 0, theme: "dark", locale: "en-US", userAgent: {}, appPackageName: "", supportsOAuthCompletion: true, supportsSourceCitationLinks: true, hostInfo: {}, isSidebarOpen: false, widget: {}, toolInput: {}, toolOutput: {}, toolResponseMetadata: {}, widgetState: null, subjectId: "", view: {}, safeArea: {}, surfaceBackgroundColor: "" });
  const grokBot = Object.fromEntries(["callTool", "sendFollowUpMessage", "openExternal", "requestDisplayMode", "setWidgetState", "notifyIntrinsicHeight", "requestClose"].map(key => [key, fn]));
  Object.assign(grokBot, { toolInput: {}, toolOutput: null, toolResponseMetadata: null, toolCancelled: null, widgetState: null, displayMode: "inline", userAgent: {}, safeArea: {}, theme: "dark", locale: "en-US" });
  assert.equal(isChatGPTHost(chatgpt), true);
  assert.equal(isChatGPTHost(grokBot), false);
  assert.equal(isChatGPTHost({}), false);
  assert.equal(isChatGPTHost(undefined), false);
});

test("the view titles itself unless ChatGPT's side panel already does", () => {
  const modes = ["inline", "fullscreen"];
  assert.equal(hostShowsTitle({ displayMode: "fullscreen", availableDisplayModes: modes }, false, true), true);
  assert.equal(hostShowsTitle({ displayMode: "inline", availableDisplayModes: ["inline"] }, false, true), true);
  assert.equal(hostShowsTitle({ displayMode: "fullscreen", availableDisplayModes: modes }, true, true), false);
  assert.equal(hostShowsTitle({ displayMode: "fullscreen", availableDisplayModes: modes }, false, false), false);
  assert.equal(hostShowsTitle({ displayMode: "inline", availableDisplayModes: modes }, false, true), false);
});

test("elapsed time reads as seconds, then minutes", () => {
  const start = "2026-11-04T10:00:00Z";
  assert.equal(elapsed(start, Date.parse(start) + 45_000), "45s");
  assert.equal(elapsed(start, Date.parse(start) + 185_000), "3m 05s");
  assert.equal(elapsed("", 0), "");
});

test("only a host that lists its display modes without fullscreen grows a list in place", () => {
  // What each host sent in ui/initialize (styles and tool info left out).
  const grokBot = { theme: "dark", displayMode: "inline", availableDisplayModes: ["inline"], locale: "en-US", timeZone: "America/New_York", platform: "desktop", userAgent: "grok-bot" };
  const chatgpt = { displayMode: "inline", availableDisplayModes: ["inline", "fullscreen"], containerDimensions: { maxWidth: 767 }, locale: "en-US", platform: "web", safeAreaInsets: { bottom: 0, left: 0, right: 0, top: 0 }, theme: "dark", userAgent: "chatgpt" };
  assert.equal(expandsInPlace(grokBot), true);
  // Any host that lists fullscreen, as ChatGPT and Claude do, lists no display modes, or sent no context yet keeps the earlier behaviour.
  for (const host of [chatgpt, { ...chatgpt, displayMode: "fullscreen" }, { availableDisplayModes: ["fullscreen"] }, { ...grokBot, availableDisplayModes: ["inline", "fullscreen"] }, {}, null, { displayMode: "inline" }, { availableDisplayModes: [] }]) {
    assert.equal(expandsInPlace(host), false, JSON.stringify(host));
  }
});

test("source card draws the one connect row show_source was asked about, connected or with Connect", () => {
  const source = { provider: "github", connected: false, repositories: [], studioUrl: "https://studio.test/#settings/projects/p/source" };
  const github = cardModel("source", { structuredContent: { ...source, connect: { service: "github", connected: false } } });
  assert.deepEqual(github.connect, { service: "github", connected: false, title: "Connect GitHub", description: CARD_WORDS.githubLine });
  const account = cardModel("source", { structuredContent: { ...source, connect: { service: "github-account", connected: true } } });
  assert.deepEqual(account.connect, { service: "github-account", connected: true, title: "Your GitHub account", description: "" });
  const claude = cardModel("source", { structuredContent: { ...source, connect: { service: "claude", connected: false } } });
  assert.equal(claude.connect.title, "Connect Claude");
  assert.equal(cardModel("source", { structuredContent: { ...source, connect: { service: "gitlab", connected: false } } }).connect, undefined);
  assert.equal(cardModel("source", { structuredContent: source }).connect, undefined);
  assert.deepEqual(connectCall("github"), { path: "github/installations?via=card" });
  assert.deepEqual(connectCall("codex"), { path: "providers/subscription?via=card", body: "codex" });
});

test("Connect opens the sign-in from the result's widget-only meta and tells the model a subscription's attempt", () => {
  const started = connectOutcome({
    structuredContent: { attemptId: "a-1", codeEntry: true, signInGuidance: "Show it with show_source" },
    _meta: { "supabuild/signIn": { authorizationUrl: "https://claude.ai/oauth/authorize?code=true" } },
  });
  assert.equal(started.done, true);
  assert.equal(started.url, "https://claude.ai/oauth/authorize?code=true");
  assert.equal(started.next, CARD_WORDS.pasteCode);
  assert.match(connectContext({ service: "claude", connected: false, title: "Connect Claude", description: "" }, started), /update providers\/subscription\/code\?attempt=a-1/);
  const github = connectOutcome({ structuredContent: { expiresInMinutes: 15 }, _meta: { "supabuild/signIn": { redirectUrl: "https://studio.test/github/authorize?state=s", installUrl: "https://github.com/apps/x/installations/new" } } });
  assert.equal(github.url, "https://studio.test/github/authorize?state=s", "with no installation yet, the browser link's callback continues to the install page");
  assert.equal(github.next, "");
  assert.doesNotMatch(connectContext({ service: "github", connected: false, title: "Connect GitHub", description: "" }, github), /attempt/);
  const device = connectOutcome({ structuredContent: {}, _meta: { "supabuild/signIn": { redirectUrl: "https://studio.test/github/authorize?state=s", userCode: "ABCD-1234", verificationUri: "https://github.com/login/device" } } });
  assert.equal(device.url, "https://github.com/login/device", "a device code needs no Studio session");
  assert.equal(device.next, CARD_WORDS.enterCode("ABCD-1234"));
  assert.equal(connectOutcome({ structuredContent: {}, _meta: { "supabuild/signIn": { redirectUrl: "javascript:alert(1)" } } }).done, false);
  assert.equal(connectOutcome({ structuredContent: { redirectUrl: "https://studio.test/github/link?state=u" } }).url, "https://studio.test/github/link?state=u", "an unpinned host's result keeps its link");
  const refused = connectOutcome({ isError: true, structuredContent: { error: { code: "forbidden", message: "Only an admin can connect GitHub." } } });
  assert.equal(refused.done, false);
  assert.match(refused.message, /^The sign-in didn’t start: /);
});

test("source card shapes connected repositories, disconnected fallback, safe URL, and drops secrets", () => {
  const connected = cardModel("source", {
    structuredContent: {
      provider: "github",
      connected: true,
      ready: true,
      repositories: [
        { fullName: "acme/api", baseBranch: "main", private: true, token: "ghs_secret", oauthUrl: "https://github.com/login/oauth?state=1" },
        { fullName: "acme/web", defaultBranch: "trunk", private: false },
      ],
      studioUrl: "https://foundry.tryhamster.com/#settings/projects/p-1/source",
      accessToken: "secret-should-not-leak",
    },
  });
  assert.deepEqual(connected, {
    kind: "source",
    provider: "github",
    connected: true,
    ready: true,
    statusLabel: "Connected",
    summary: "",
    repositories: [
      { fullName: "acme/api", baseBranch: "main", private: true },
      { fullName: "acme/web", baseBranch: "trunk", private: false },
    ],
    actionLabel: "Open in Hamster",
    studioUrl: "https://foundry.tryhamster.com/#settings/projects/p-1/source",
  });
  assert.equal(JSON.stringify(connected).includes("secret"), false);
  assert.equal(JSON.stringify(connected).includes("oauth"), false);

  const disconnected = cardModel("github", {
    structuredContent: {
      provider: "github",
      connected: false,
      repositories: [],
      studioUrl: "javascript:alert(1)",
    },
  });
  assert.equal(disconnected.kind, "source");
  assert.equal(disconnected.statusLabel, "Not connected");
  assert.equal(disconnected.actionLabel, "Connect GitHub");
  assert.equal(disconnected.studioUrl, "");
});

test("non-reply cards hold no text field: only Question and Message offer inline direct reply", () => {
  const folder = new URL("./mcp-apps/", import.meta.url);
  const chief = new URL("./chief/cards/", import.meta.url);
  const ALLOW_INLINE_REPLY = new Set(["cards/Question.tsx", "cards/Message.tsx"]);
  const sources = ["View.tsx", ...readdirSync(new URL("cards/", folder)).map(name => `cards/${name}`)].filter(name => /\.tsx$/.test(name) && !ALLOW_INLINE_REPLY.has(name));
  assert.ok(sources.length > 5);
  const files = [...sources.map(name => new URL(name, folder)), ...readdirSync(chief).filter(name => /\.tsx$/.test(name)).map(name => new URL(name, chief))];
  for (const file of files) {
    const source = readFileSync(file, "utf8");
    assert.doesNotMatch(source, /<(input|textarea|select|Input|Textarea|Select)\b|contentEditable|SubmitField|role="(textbox|searchbox|combobox)"/, file.pathname);
  }
  // The full page's timeline draws Studio's own lines, which answer a question in a field only when given `answering`.
  const timeline = readFileSync(new URL("cards/ThreadTimeline.tsx", folder), "utf8");
  assert.match(timeline, /<TimelineEventLine /);
  assert.doesNotMatch(timeline, /answering/);
});

test("Question card shapes thread prompt, options, and direct MCP answer path", () => {
  const card = cardModel("question", ok({
    threadId: DOC,
    threadTitle: "Frankfurt cutover dry run",
    threadState: "waiting",
    project: { name: "System", slug: "system" },
    questionId: "q-1",
    question: "Which abort threshold?",
    answer: null,
    options: [{ id: "same", label: "Keep 25%" }, { id: "tighter", label: "Tighten to 1%" }],
    openCount: 1,
    studioUrl: `${ORIGIN}/threads/${DOC}`,
  }));
  assert.equal(card.kind, "question");
  assert.equal(card.projectName, "System");
  assert.equal(card.threadTitle, "Frankfurt cutover dry run");
  assert.equal(card.options.length, 2);
  assert.equal(
    questionAnswerPath(card, "op-123"),
    `threads/${DOC}/questions/q-1?key=mcp-app:answer-op-123`,
  );
  assert.deepEqual(questionAnswerOutcome(ok({ ok: true })), { done: true, message: "", retry: false, refresh: false });
  const refused = questionAnswerOutcome({ isError: true, structuredContent: { error: { code: "conflict", message: "Already answered" } } });
  assert.equal(refused.done, false);
  assert.equal(refused.refresh, true);
  assert.equal(cardKind(null, "show_question"), "question");
});

test("Incident card shapes severity, status, summary, impact, and linked thread", () => {
  const card = cardModel("incident", ok({
    incidentId: OTHER,
    title: "Checkout 5xx spike",
    severity: "critical",
    status: "open",
    summary: "Error rate exceeded 5%.",
    impact: "12% of EU checkouts failing.",
    service: "checkout-api",
    environment: "production",
    threadId: DOC,
    threadUrl: `${ORIGIN}/threads/${DOC}`,
    studioUrl: `${ORIGIN}/projects/${PROJECT}/incidents/${OTHER}`,
  }));
  assert.equal(card.kind, "incident");
  assert.equal(card.severityLabel, "Critical");
  assert.equal(card.statusLabel, "Open");
  assert.equal(card.impact, "12% of EU checkouts failing.");
  assert.equal(card.threadUrl, `${ORIGIN}/threads/${DOC}`);
  assert.equal(cardKind(null, "show_incident"), "incident");
  assert.equal(
    messageReplyPath({ messageId: "m-1" }, "op-9"),
    "messages/m-1?key=mcp-app:reply-op-9",
  );
});

test("a question keeps Studio's own links as links and leaves others as written", () => {
  const question = "Choose a branch in [the project's Source settings](https://acme.example/#settings/projects/p/source), or read [this](https://evil.example/x).";
  assert.deepEqual(proseParts(question, "https://acme.example/threads/t1"), [
    { text: "Choose a branch in " },
    { text: "the project's Source settings", href: "https://acme.example/#settings/projects/p/source" },
    { text: ", or read [this](https://evil.example/x)." },
  ]);
  assert.deepEqual(proseParts("No links.", ""), [{ text: "No links." }]);
});

test("a card links the Settings pages a waiting thread names, on this Studio", () => {
  const waiting = "Check your keys in Settings → Personal → Inference → Connections, or ask an admin to change the Default model in Settings → Instance → Inference → Models.";
  assert.deepEqual(proseParts(waiting, "https://acme.example/threads/t1"), [
    { text: "Check your keys in " },
    { text: "Settings → Personal → Inference → Connections", href: "https://acme.example/#settings/personal-inference?tab=connections" },
    { text: ", or ask an admin to change the Default model in " },
    { text: "Settings → Instance → Inference → Models", href: "https://acme.example/#settings/instance-inference?tab=models" },
    { text: "." },
  ]);
  // Without this Studio's address there is nothing to open.
  assert.deepEqual(proseParts(waiting, ""), [{ text: waiting }]);
});

test("a click on a card's link opens Studio's own pages through the host and never moves the card", () => {
  const origin = "https://acme.example";
  assert.equal(hostLink("#settings/instance-inference?tab=models", origin), "https://acme.example/#settings/instance-inference?tab=models");
  assert.equal(hostLink("/#settings/instance-inference?tab=models", origin), "https://acme.example/#settings/instance-inference?tab=models");
  assert.equal(hostLink("#thread=t1", origin), "https://acme.example/#thread=t1");
  assert.equal(hostLink("https://github.example/pull/1", origin), "https://github.example/pull/1");
  assert.equal(hostLink("/#settings/agents", ""), "");
  for (const inPlace of ["#user-content-fn-1", "", null, undefined]) assert.equal(hostLink(inPlace, origin), null);
});
