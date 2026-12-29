// @ts-check
/** @import { StatusTone } from "./components/StatusPill" */
import { STANDING_TONES } from "./thread-artifacts.mjs";
import { statusTone } from "./thread-list-presentation.mjs";

/** The words Chief's cards also carry, each under the word Knowledge or the Threads page has for it.
 * @type {Record<string, string>} */
const SAME_AS = {
  attention: "waiting", success: "done", danger: "failed",
  pending: "proposed", accept: "accepted", approved: "accepted", reject: "rejected", declined: "rejected", retire: "retired", historical: "superseded",
  blocked: "waiting", needs_input: "waiting", paused: "waiting", error: "failed",
  completed: "done", merged: "done", finished: "done", published: "done", sent: "done",
  replaced: "closed", dropped: "closed", cancelled: "closed",
};

/** @param {string} word @returns {StatusTone | undefined} */
function wordTone(word) {
  // The server words only finished work "Closed"; in lower case it is the bare key, which gives no reason.
  if (word === "Closed") return statusTone("closed", { reason: "finished", note: null });
  const key = word.toLowerCase().replaceAll(" ", "_");
  const same = key.startsWith("waiting_on_") ? "waiting" : SAME_AS[key] ?? key;
  return STANDING_TONES[same] ?? statusTone(same);
}

/** The dot of a status on one of Chief's cards: a decision's as Knowledge shows it, a thread's as the Threads page
 * does. `tone` is the server's, and wins where it says something; `state` is the thread's own state, for a tone that does not.
 * @param {string} label @param {string} [tone] @param {string} [state] @returns {StatusTone | undefined} */
export function cardStatusTone(label, tone = "", state = label.toLowerCase()) {
  return STANDING_TONES[label.toLowerCase()] ?? wordTone(tone) ?? wordTone(state);
}
