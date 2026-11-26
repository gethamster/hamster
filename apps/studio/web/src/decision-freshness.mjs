import { formatHistoryDate } from "./history-timeline.mjs";
import { splitFrontmatter } from "./markdown.mjs";

/** How often an open document that waits for a decision is read again while the tab is visible. */
export const DECISION_REFRESH_MS = 10_000;

const VERBS = { accept: "accepted", reject: "rejected", retire: "archived" };
const ACTION_OF = { accepted: "accept", rejected: "reject", retired: "retire" };

/** Whether the document view still asks for a decision: a proposal, or an accepted document with pending changes. */
export function awaitsDecision(view) {
  return !!view && (view.document.standing === "proposed" || !!view.pending);
}

/** The plain line that replaces the decision controls on a decided document, from its newest matching receipt:
 * "Edwin Chow accepted this on Nov 25th, 9:24AM." `null` while it still waits, or when no receipt says who. */
export function settledLine(view, me) {
  if (!view || awaitsDecision(view)) return null;
  const action = ACTION_OF[view.document.status ?? ""];
  if (!action) return null;
  const receipt = (view.receipts ?? []).find(receipt => receipt.action === action && !(receipt.superseded ?? []).includes(view.document.id));
  if (!receipt) return null;
  const who = receipt.actorId && receipt.actorId === me ? "You" : receipt.actor;
  const when = formatHistoryDate(receipt.at);
  return `${who} ${VERBS[action]} this${when ? ` on ${when}` : ""}.`;
}

function text(view) {
  return [view.document.title ?? "", splitFrontmatter(view.document.content).body, view.pending?.content ?? ""].join("\n");
}

/** What a person is told when the open document changed under them and still waits for a decision: who updated it.
 * `null` when nothing they read changed, when they made the change, or when it is now decided (`settledLine` says so). */
export function changeNotice(before, after, me) {
  if (!before || !after || before.document.id !== after.document.id) return null;
  if (!awaitsDecision(before) || !awaitsDecision(after) || text(before) === text(after)) return null;
  const latest = [...(after.history ?? [])].sort((left, right) => Date.parse(right.at) - Date.parse(left.at))[0];
  if (latest?.actorId && latest.actorId === me) return null;
  return latest?.actor ? `${latest.actor} updated this. Showing the latest.` : "This was updated. Showing the latest.";
}

/** Whether the person who had the document open in this state now sees it decided by someone else: the controls give
 * way to the settled line, with nothing more to do. */
export function decidedElsewhere(opened, view, me) {
  if (!opened || !view || !awaitsDecision(opened) || awaitsDecision(view)) return false;
  const line = settledLine(view, me);
  return !!line && !line.startsWith("You ");
}
