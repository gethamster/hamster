// Folding a thread timeline's long runs of system activity. Between two full-size items (people's
// words, proposals and decisions, media, outcomes) a run of FOLD_AT or more small system lines
// (changes, joins, published notes, people added or removed, sandbox starts) folds into one
// expandable summary; a shorter run stays as it is. Nothing is dropped: the fold holds every line.
import { eventTime } from './thread-timeline.mjs';

/** The shortest run of system lines that folds. */
export const FOLD_AT = 4;

/**
 * `entries` in order, each `{ event?, at }` (an entry without a system `event` is full size), as
 * `{ entry }` items and `{ fold }` items, where a fold is `{ key, entries, summary }`.
 */
export function foldRuns(entries, min = FOLD_AT) {
  const out = [];
  let run = [];
  const flush = () => {
    if (run.length >= min) out.push({ fold: { key: `fold:${run[0].event.key}`, entries: run, summary: foldSummary(run.map(entry => entry.event)) } });
    else out.push(...run.map(entry => ({ entry })));
    run = [];
  };
  for (const entry of entries) {
    if (entry?.event?.system) { run = [...run, entry]; continue; }
    flush();
    out.push({ entry });
  }
  flush();
  return out;
}

const plural = (count, one, many) => `${count} ${count === 1 ? one : many}`;

/** What a run of system lines did, as counted parts, in a fixed order. */
function parts(events) {
  const count = test => events.filter(test).length;
  const change = state => event => event.kind === 'change' && event.state === state;
  const changeParts = [
    ['merged', count(change('merged'))], ['dropped', count(change('rejected'))],
    ['awaiting review', count(event => event.kind === 'change' && !['merged', 'rejected'].includes(event.state))],
  ].filter(([, n]) => n > 0)
    // "2 changes merged, 1 dropped": the first count names what it counts.
    .map(([what, n], index) => index === 0 ? `${plural(n, 'change', 'changes')} ${what}` : `${n} ${what}`);
  const results = events.reduce((sum, event) => sum + (event.results?.length ?? 0) + (event.result ? 1 : 0), 0);
  const notes = count(event => event.kind === 'knowledge' && !event.result);
  return [
    ...changeParts,
    results ? plural(results, 'result', 'results') : null,
    notes ? plural(notes, 'note', 'notes') : null,
    count(event => event.join) ? plural(count(event => event.join), 'join', 'joins') : null,
    count(event => event.entry === 'participant_added') ? `${plural(count(event => event.entry === 'participant_added'), 'person', 'people')} added` : null,
    count(event => event.entry === 'participant_removed') ? `${plural(count(event => event.entry === 'participant_removed'), 'person', 'people')} removed` : null,
    count(event => event.kind === 'sandbox') ? plural(count(event => event.kind === 'sandbox'), 'sandbox update', 'sandbox updates') : null,
  ].filter(Boolean);
}

/** Who did a run: one name, two names, or how many people. */
function who(events) {
  const names = [...new Set(events.map(event => event.actor).filter(Boolean))];
  if (names.length === 0) return '';
  if (names.length <= 2) return `${names.join(' and ')}: `;
  return `${names.length} people: `;
}

/** "Edwin: 2 changes merged, 1 dropped, 2 results · 7:09 AM – 12:06 PM". */
export function foldSummary(events, now = new Date()) {
  const times = events.map(event => event.at).filter(Boolean);
  const first = times[0];
  const last = times.at(-1);
  const span = first && last && first !== last ? `${eventTime(first, now)} – ${eventTime(last, now)}` : first ? eventTime(first, now) : '';
  const said = parts(events).join(', ') || plural(events.length, 'update', 'updates');
  return `${who(events)}${said}${span ? ` · ${span}` : ''}`;
}
