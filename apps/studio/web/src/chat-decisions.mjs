// What the decision review page shows, kept apart from the component so it can be tested.

/** The labels an admin can give. A posted note is judged helpful or not; a silent decision is judged right or missed. */
const POSTED_LABELS = [{ value: 'helpful', text: 'Helpful' }, { value: 'not_helpful', text: 'Not helpful' }];
const SILENT_LABELS = [{ value: 'correct_silence', text: 'Right to stay silent' }, { value: 'should_have_posted', text: 'Should have posted' }];

export const labelsFor = (decision) => (decision.posted ? POSTED_LABELS : SILENT_LABELS);
export const labelText = (value) => [...POSTED_LABELS, ...SILENT_LABELS].find(l => l.value === value)?.text ?? value;

const VETO_REASONS = {
  too_short: 'The messages were too short to judge.',
  no_project: 'No project was chosen for this app.',
  retrieval_failed: 'The knowledge search failed.',
  no_candidate: 'Nothing in the knowledge matched.',
};

/** One sentence on what the bot did. */
export function botAction(decision) {
  if (decision.posted) return 'Posted a note in the thread.';
  if (decision.post?.failure) return 'Tried to post a note, but Slack refused.';
  if (decision.outcome === 'failed') return 'The decision model failed, so the bot stayed silent.';
  if (decision.outcome === 'vetoed') return VETO_REASONS[decision.reason] ?? 'Nothing cleared the first check, so the bot stayed silent.';
  if (decision.suppressedReason === 'channel_ambient_shadow') return decision.shouldEngage ? 'Would have posted, but this channel is in shadow mode. It stayed silent.' : 'Judged a note would not help. This channel is in shadow mode.';
  if (decision.suppressedReason === 'muted') return 'Would have posted, but the channel or thread was muted while the decision ran.';
  if (decision.suppressedReason === 'channel_ambient_off') return 'Would have posted, but ambient engagement was turned off while the decision ran.';
  if (decision.suppressedReason === 'react_not_available') return 'Chose a reaction, which this app cannot add yet. It stayed silent.';
  return decision.shouldEngage ? 'Stayed silent.' : 'Judged a note would not help, so it stayed silent.';
}

/** The query string for the list: only the filters that are set. `cursor` is the previous page's `next`. */
export function decisionQuery(filter, cursor) {
  const query = new URLSearchParams();
  if (filter.posted !== 'all') query.set('posted', String(filter.posted === 'posted'));
  if (filter.outcome !== 'all') query.set('outcome', filter.outcome);
  if (filter.labelled !== 'all') query.set('labelled', String(filter.labelled === 'labelled'));
  if (filter.nearThreshold) query.set('nearThreshold', 'true');
  // A date input gives a day; the filter starts at the beginning of that day here.
  if (filter.since) query.set('from', new Date(`${filter.since}T00:00:00`).toISOString());
  if (cursor) { query.set('beforeAt', cursor.beforeAt); query.set('beforeId', cursor.beforeId); }
  const text = query.toString();
  return text ? `?${text}` : '';
}

export const percent = (share) => `${Math.round(share * 100)}%`;

/** The precision line: of posted notes an admin labelled, the share labelled helpful. */
export function precisionLine(summary) {
  if (summary.precision === null || summary.precision === undefined) {
    return summary.posted === 0 ? 'The bot has posted no notes yet.' : 'Label posted notes to see how many were helpful.';
  }
  const open = summary.posted - summary.postedLabelled;
  const rest = open === 0 ? '' : ` ${open} posted ${open === 1 ? 'note is' : 'notes are'} not labelled.`;
  return `${summary.helpful} of ${summary.postedLabelled} labelled notes were helpful (${percent(summary.precision)}).${rest}`;
}
