// The delivery sandbox entry in words a person reads: a short status, a plain summary, and the
// delivery's full report for the details disclosure. The report is the delivery agent's own text
// (`teamWork.progress`); it names repositories, branches and commits by id, so the summary
// shortens them and the full report keeps them.
import { progressInNotice } from './work-summary-text.mjs';

const STATES = {
  queued: 'Queued', running: 'Working', ready: 'Waiting for a message', blocked: 'Needs attention',
  completed: 'Finished', stopped: 'Stopped', failed: 'Failed',
};
const UUID = /\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b/gi;
/** A parenthesis that only carries an id, such as "(repository ID 1f2e…)". */
const ID_ASIDE = /\s*\([^()]*\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b[^()]*\)/gi;
const SHA = /\b[0-9a-f]{40}\b/gi;
const SENTENCE_END = /(?<=[.!?])\s+(?=[A-Z"'`(])/;

/** Text with ids made short: an aside that only names an id goes, a uuid keeps 8 characters and a commit 7. */
export function shortenIds(text) {
  return String(text ?? '').replace(ID_ASIDE, '').replace(UUID, id => id.slice(0, 8)).replace(SHA, sha => sha.slice(0, 7));
}

/** The first sentence of `text`, at most `max` characters. */
function firstSentence(text, max = 220) {
  const first = String(text ?? '').trim().split(SENTENCE_END)[0] ?? '';
  return first.length > max ? `${first.slice(0, max - 1).trimEnd()}…` : first;
}

/** Run-on text as paragraphs of two sentences; text that already has lines keeps them. */
export function paragraphs(text) {
  const trimmed = String(text ?? '').trim();
  if (!trimmed || trimmed.includes('\n')) return trimmed;
  const sentences = trimmed.split(SENTENCE_END);
  const groups = [];
  for (let index = 0; index < sentences.length; index += 2) groups.push(sentences.slice(index, index + 2).join(' '));
  return groups.join('\n\n');
}

/** The sandbox's state in a few words: the work's state, then its workspace's. */
export function sandboxStatus(work) {
  const state = STATES[work?.state] ?? null;
  const workspace = work?.workspace;
  const place = !workspace || work?.state === 'stopped' ? null
    : workspace.previewHeld ? 'preview in use'
      : workspace.phase === 'suspended' ? 'paused, draft saved'
        : workspace.phase === 'suspending' ? 'pausing'
          : null;
  return [state, place].filter(Boolean).join(' · ') || null;
}

/**
 * The plain summary: the newest delivered title of finished work, failed work's retry message,
 * else the first sentence of the report with its ids shortened. `report` is the whole report for the details disclosure,
 * in paragraphs, or null when the summary already says all of it.
 */
export function sandboxSummary(work) {
  // While the notice on the page says it, the server's recovery line goes, unless it folds in earlier losses: then it
  // holds outcomes the notice's one sentence cannot, so it stays as the report, without a summary.
  const recovery = progressInNotice(work);
  const progress = recovery && !work.recovery.replaces?.length ? '' : String(work?.progress ?? '').trim();
  // Failed work's own message already holds its last progress and how to retry (`workSummaryText`).
  const waiting = work?.attention?.waitingFor;
  if (work?.state === 'failed' && waiting?.kind === 'failed' && waiting.message) {
    return { summary: shortenIds(waiting.message), report: progress && progress !== waiting.message ? paragraphs(progress) : null };
  }
  const delivered = work?.state === 'completed' ? [...(work?.results ?? [])].reverse().find(result => result?.delivered?.title)?.delivered : null;
  const summary = delivered?.title ?? (progress && !recovery ? shortenIds(firstSentence(progress)) : null);
  const full = delivered?.details?.trim() || progress;
  const report = full && full !== summary ? paragraphs(full) : null;
  return { summary, report };
}
