// The thread timeline's Walkthrough card: the images the thread's agent chose to show
// its change. Each of `teamWork.screenshots` is one item Studio recorded: a sandbox
// generation's image at an index, with the agent's caption and, for half of a
// Before / After pair, its side. Image URLs are rebuilt from the thread and item ids,
// so a record can never point the member elsewhere; a caption is the agent's text and
// only ever renders as text.

import { timelineIndex } from './timeline-placement.mjs';

const SIDES = { before: 'Before', after: 'After' };

/** One walkthrough item as shown: `{ side, image: { index, name, src } }`, where `name` is the caption as shown
 * ("Before · The plan picker") and `side` is its half of a pair, if any; null without a caption. Studio's timeline and
 * the MCP Apps thread card both draw items through it. */
export function walkthroughImage(index, caption, side, src) {
  const text = typeof caption === 'string' ? caption.trim() : '';
  if (!text) return null;
  const shown = SIDES[side];
  return { side: shown, image: { index, name: shown ? `${shown} · ${text}` : text, src } };
}

function image(threadId, shot) {
  if (typeof shot?.id !== 'string' || !shot.id || !Number.isInteger(shot.index)) return null;
  return walkthroughImage(shot.index, shot.caption, shot.side,
    `/api/v1/threads/${encodeURIComponent(threadId)}/screenshots/${encodeURIComponent(shot.id)}`);
}

/** In index order: a before directly followed by an after is one row, a pair; every other item is a row of its own. */
export function walkthroughRows(items) {
  const rows = [];
  for (let at = 0; at < items.length; at += 1) {
    const [item, next] = [items[at], items[at + 1]];
    if (item.side === 'Before' && next?.side === 'After') {
      rows.push([item.image, next.image]);
      at += 1;
    } else rows.push([item.image]);
  }
  return rows;
}

/**
 * One `{ index, walkthrough }` per sandbox generation that sent an item, placed at
 * its newest item (see `timelineIndex`). `walkthrough` is `{ key, rows }`; each row
 * is one image or a Before / After pair, `{ index, name, src }` each, where `name`
 * is the caption as shown. A later item at an index replaces the earlier one.
 */
export function walkthroughs(threadId, messages, shots) {
  if (!Array.isArray(shots) || typeof threadId !== 'string' || !threadId) return [];
  const generations = new Map();
  for (const shot of shots) {
    const shown = image(threadId, shot);
    if (!shown) continue;
    const key = String(shot.generation ?? '');
    const generation = generations.get(key) ?? { key, items: new Map(), at: null };
    generation.items.set(shown.image.index, shown);
    const time = Date.parse(shot.at);
    if (!Number.isNaN(time) && !(Date.parse(generation.at) >= time)) generation.at = shot.at;
    generations.set(key, generation);
  }
  return [...generations.values()].map(({ key, items, at }) => ({
    index: timelineIndex(messages, at), at,
    walkthrough: { key, rows: walkthroughRows([...items.values()].sort((a, b) => a.image.index - b.image.index)) },
  }));
}
