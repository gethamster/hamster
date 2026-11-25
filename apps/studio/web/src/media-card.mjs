// The thread timeline's media card (decision 622a0587, section 6.1): the images and videos on a
// thread, each shown at the time it was attached. One person's uploads within two minutes of
// the first share one card; a delivery walkthrough generation is one card labelled
// "Walkthrough"; a Before / After pair sits side by side. Items a message refers to (sent with
// the composer) show under that message instead, so nothing shows twice. URLs are rebuilt from
// item ids, so a record can never point the member elsewhere; a caption only renders as text.

import { timelineIndex } from './timeline-placement.mjs';
import { walkthroughRows } from './walkthrough-line.mjs';

/** One person's uploads this close to the first of a card join that card. */
export const GROUP_WINDOW_MS = 2 * 60 * 1000;

const SIDES = { before: 'Before', after: 'After' };
const mediaUrl = (id, preview) => `/api/v1/media/${encodeURIComponent(id)}${preview ? '/preview' : ''}`;

/** One item as a card shows it, or null for a record it can't show: `{ key, kind, name, src,
 * poster? }`, where `name` is the caption with its side ("Before · The plan picker"), `src` the
 * original file, and `poster` a video's still when it has one. */
export function mediaTile(item) {
  if (typeof item?.id !== 'string' || !item.id) return null;
  const caption = typeof item.caption === 'string' ? item.caption.trim() : '';
  if (!caption || (item.kind !== 'image' && item.kind !== 'video')) return null;
  const side = SIDES[item.side];
  return {
    side,
    pair: typeof item.pair === 'string' && item.pair ? item.pair : undefined,
    image: {
      key: item.id,
      kind: item.kind,
      name: side && !caption.toLowerCase().startsWith(side.toLowerCase()) ? `${side} · ${caption}` : caption,
      src: mediaUrl(item.id, false),
      ...(item.kind === 'video' && item.posterId ? { poster: mediaUrl(item.id, true) } : {}),
    },
  };
}

/** Rows of a card: two items with the same pair key are one row, Before then After, where the
 * first of them was; otherwise a Before directly followed by an After is a pair (the walkthrough
 * rule), and every other item is a row of its own. */
export function mediaRows(tiles) {
  const paired = new Map();
  for (const tile of tiles) {
    if (!tile.pair || !tile.side) continue;
    paired.set(tile.pair, [...(paired.get(tile.pair) ?? []), tile]);
  }
  const rows = [];
  const loose = [];
  const flush = () => { rows.push(...walkthroughRows(loose.splice(0))); };
  const placed = new Set();
  for (const tile of tiles) {
    const group = tile.pair ? paired.get(tile.pair) : undefined;
    const before = group?.find(t => t.side === 'Before');
    const after = group?.find(t => t.side === 'After');
    if (before && after) {
      if (placed.has(tile.pair)) continue;
      placed.add(tile.pair);
      flush();
      rows.push([before.image, after.image]);
      continue;
    }
    loose.push(tile);
  }
  flush();
  return rows;
}

const time = at => Date.parse(at);

/** A card: `{ key, label, by, count, rows }`. `label` is "Walkthrough" for a walkthrough. */
function card(key, items, { label = null } = {}) {
  const tiles = items.map(mediaTile).filter(Boolean);
  if (!tiles.length) return null;
  return { key, label, by: label ? null : (items[0].by ?? null), count: tiles.length, rows: mediaRows(tiles) };
}

/**
 * The thread's media cards, each `{ index, at, card }` placed at its newest item (see
 * `timelineIndex`). `media` is the thread detail's `media`, oldest first; ids in `shownWith`
 * (items messages refer to) are left out. Walkthrough items group by sandbox generation in
 * index order; other items group by who attached them, within GROUP_WINDOW_MS of a card's
 * first item and with no timeline line between them: `breaks` are the times of the timeline's
 * other entries (lines, previews), so a screenshot shared before a change was raised and one
 * shared after it are two cards, each at its own place.
 */
export function mediaCards(messages, media, shownWith = new Set(), breaks = []) {
  const stops = (Array.isArray(breaks) ? breaks : []).map(time).filter(at => !Number.isNaN(at));
  const between = (from, to) => stops.some(at => at > from && at <= to);
  if (!Array.isArray(media)) return [];
  const items = media.filter(item => item && !shownWith.has(item.id) && !Number.isNaN(time(item.at)))
    .sort((a, b) => time(a.at) - time(b.at));
  const groups = [];
  const walkthroughs = new Map();
  for (const item of items) {
    if (item.source === 'walkthrough') {
      const key = `walkthrough:${item.generation ?? ''}`;
      const group = walkthroughs.get(key) ?? { key, walkthrough: true, items: [] };
      if (!walkthroughs.has(key)) { walkthroughs.set(key, group); groups.push(group); }
      group.items.push(item);
      continue;
    }
    const open = groups.findLast(group => !group.walkthrough);
    if (open && open.byId === item.byId && time(item.at) - time(open.items[0].at) <= GROUP_WINDOW_MS
      && !between(time(open.items.at(-1).at), time(item.at))) {
      open.items.push(item);
    } else groups.push({ key: `media:${item.id}`, byId: item.byId, items: [item] });
  }
  return groups.flatMap(group => {
    const ordered = group.walkthrough
      ? [...group.items].sort((a, b) => (a.index ?? 0) - (b.index ?? 0))
      : group.items;
    const made = card(group.key, ordered, { label: group.walkthrough ? 'Walkthrough' : null });
    if (!made) return [];
    const newest = group.items.reduce((at, item) => (time(item.at) > time(at) ? item.at : at), group.items[0].at);
    return [{ index: timelineIndex(messages, newest), at: newest, card: made }];
  });
}

/** The ids of media the messages refer to (`mediaIds`, set by the server when a message is
 * sent with images or videos). */
export function referencedMedia(messages) {
  return new Set((messages ?? []).flatMap(message => (Array.isArray(message?.mediaIds) ? message.mediaIds : [])));
}

/** The card under a message for the media it refers to, in the order it names them, or null
 * when none of them is (still) on the thread. */
export function messageMediaCard(message, media) {
  const ids = Array.isArray(message?.mediaIds) ? message.mediaIds : [];
  if (!ids.length || !Array.isArray(media)) return null;
  const byId = new Map(media.map(item => [item?.id, item]));
  const items = ids.map(id => byId.get(id)).filter(Boolean);
  return items.length ? card(`message:${message.id ?? ids[0]}`, items) : null;
}

/** The walkthrough screenshots (`teamWork.screenshots`) that are not also in the thread's
 * `media`. A delivery walkthrough item is a media item under the screenshot's own id (build step
 * 4), so it shows through `media` once; `screenshots` stays for clients, and only an item still
 * recorded the older way (not moved into media yet) shows from it. */
export function screenshotsOutsideMedia(screenshots, media) {
  if (!Array.isArray(screenshots)) return [];
  const inMedia = new Set((Array.isArray(media) ? media : []).map(item => item?.id).filter(Boolean));
  return screenshots.filter(shot => !inMedia.has(shot?.id));
}

/** A walkthrough from the older record (`walkthroughs` in walkthrough-line.mjs) as a card. */
export function walkthroughCard(walkthrough) {
  return {
    key: `screenshots:${walkthrough.key}`,
    label: 'Walkthrough',
    by: null,
    count: walkthrough.rows.flat().length,
    rows: walkthrough.rows.map(row => row.map(image => ({ key: String(image.index), kind: 'image', name: image.name, src: image.src }))),
  };
}
