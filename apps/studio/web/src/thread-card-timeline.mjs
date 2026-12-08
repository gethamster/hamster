// The thread card's full view tells the thread as Studio's thread page does (`ThreadDetail.tsx`
// `Detail`): the same lines, bubbles and media, placed by the same models, from the card's
// `show_thread` read instead of Studio's thread detail. The read is `team_work.rs` `status_with`,
// the object Studio's page holds as `teamWork`, with the newest conversation entries, who is
// involved, its media list and, from widget-only `_meta`, the media's inline images.
import { exchangeMessages, timelineEvents, timelinePlacements } from './thread-timeline.mjs';
import { mediaCards, messageMediaCard, referencedMedia } from './media-card.mjs';
import { readThreadActivity } from './thread-activity.mjs';

const object = value => value && typeof value === 'object' && !Array.isArray(value) ? value : {};
const list = value => Array.isArray(value) ? value : [];

/** The server folds long runs of system entries (`quiet.rs` `fold`); Studio's timeline folds them itself
 * (`foldedNodes`) and tells a folded entry as nothing, so each run goes back to its entries. */
const unfolded = entries => list(entries).flatMap(entry => object(entry).kind === 'folded' ? unfolded(entry.entries) : [entry]);

/** The read as the thread Studio's timeline models take. It names no viewer, has no Chief conversation id
 * (`origin` says only when and whose) and no records, so nothing it gives opens Studio's own panels. */
export function cardThread(read) {
  const source = object(read);
  const involved = object(source.involved);
  return {
    id: String(source.threadId ?? ''),
    title: String(source.title ?? ''),
    teamWork: source,
    conversation: unfolded(source.conversation),
    localSessions: list(involved.localSessions),
    origin: source.origin ? { ...object(source.origin), conversationId: null } : null,
    media: list(source.media),
    members: list(involved.members),
    records: { artifacts: [], prototypes: [], releases: [], approvals: [] },
    knowledgeProposals: [],
  };
}

/** A media card with each item drawn from what the card may show (`inline`, the card's `_meta` media): an
 * image as its inline data, a video from its member link with its poster; an item it has no copy of, and any
 * live view, left out. Null when nothing is left. */
function shown(card, inline) {
  if (!card) return null;
  const byId = new Map(list(inline).map(image => [image.id, image]));
  const rows = card.rows.map(row => row.flatMap(tile => {
    const copy = byId.get(tile.key);
    if (!copy) return [];
    if (tile.kind === 'image' && copy.src && !copy.video) return [{ ...tile, src: copy.src }];
    if (tile.kind === 'video' && copy.video) return [{ ...tile, src: copy.video, poster: copy.src || undefined }];
    return [];
  })).filter(row => row.length);
  const count = rows.flat().length;
  return count ? { ...card, count, rows } : null;
}

/**
 * The full view's timeline: people's messages oldest first, each with the media it refers to, and what
 * happened around them (`placed`, each at the message index it goes before, `messages.length` for after the
 * last): the timeline's lines and the media cards. `earlier` says older entries exist than the read holds.
 */
export function cardTimeline(read, inline) {
  const thread = cardThread(read);
  const messages = exchangeMessages(thread).sort((a, b) => Date.parse(a.at) - Date.parse(b.at));
  const events = timelinePlacements(messages, timelineEvents(thread));
  const media = mediaCards(messages, thread.media, referencedMedia(messages), events.map(placed => placed.event.at))
    .flatMap(placed => {
      const card = shown(placed.card, inline);
      return card ? [{ ...placed, card }] : [];
    });
  return {
    earlier: Boolean(object(read).earlier),
    messages: messages.map(message => ({ ...message, media: shown(messageMediaCard(message, thread.media), inline) })),
    events,
    media,
  };
}

/** The status Studio's page shows above its composer (`ThreadActivityIndicator`), from the read's own `activity`
 * as just read at `now`: its label and whether the work moves. Ended work shows none, since its timeline's last
 * line already says how it ended (`ThreadDetail.tsx` `workEnded`). */
export function cardStatus(read, now = Date.now()) {
  const work = object(read);
  const { animate, label } = readThreadActivity({ activity: work.activity, work, response: { receivedAt: now }, now });
  return object(work.attention).state === 'Done' && !animate ? { animate: false, label: '' } : { animate, label };
}
