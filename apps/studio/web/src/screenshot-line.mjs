// The thread timeline's Before | After card for the app the thread changes.
// Each of `teamWork.screenshots` is one PNG Studio recorded when the thread's agent
// sent it; a sandbox generation sends at most one before and one after. Image URLs
// are rebuilt from the thread and screenshot ids, so a record can never point the
// member elsewhere.

import { timelineIndex } from './timeline-placement.mjs';

const LABELS = ['before', 'after'];

function image(threadId, shot) {
  return typeof shot?.id === 'string' && shot.id
    ? { name: shot.label === 'before' ? 'Before' : 'After', src: `/api/v1/threads/${encodeURIComponent(threadId)}/screenshots/${encodeURIComponent(shot.id)}` }
    : null;
}

/**
 * One `{ index, pair }` per sandbox generation that sent a screenshot, placed at
 * its newest shot (see `timelineIndex`). `pair` is `{ key, before, after }`;
 * a missing side is null.
 */
export function screenshotPairs(threadId, messages, shots) {
  if (!Array.isArray(shots) || typeof threadId !== 'string' || !threadId) return [];
  const pairs = new Map();
  for (const shot of shots) {
    const shown = LABELS.includes(shot?.label) && image(threadId, shot);
    if (!shown) continue;
    const key = String(shot.generation ?? '');
    const pair = pairs.get(key) ?? { key, before: null, after: null, at: null };
    pair[shot.label] = shown;
    const time = Date.parse(shot.at);
    if (!Number.isNaN(time) && !(Date.parse(pair.at) >= time)) pair.at = shot.at;
    pairs.set(key, pair);
  }
  return [...pairs.values()].map(({ at, ...pair }) => ({ index: timelineIndex(messages, at), pair }));
}
