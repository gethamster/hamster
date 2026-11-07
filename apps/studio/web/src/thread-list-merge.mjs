// A delivery thread's team work (state, progress, questions, results) changes without bumping
// the thread's version, so a poll must compare it too or an open page never sees work finish.
const teamWorkKey = item => JSON.stringify(item.teamWork ?? null);

/** The thread to keep when a response arrives: the one the page holds unless the response is at
 * least as new, so a slow, older response never replaces a newer thread. */
export function newerThread(previous, incoming) {
  return previous.version > incoming.version ? previous : incoming;
}

/** The thread list after a poll: the incoming threads, except one the page already holds at a
 * newer version, and the previous list itself when nothing changed (so nothing re-renders).
 * `createdSince` names threads this page created after the poll was issued: the poll's snapshot
 * predates them, so their absence from it is not a removal and they stay at the top. */
export function mergeThreadList(previous, incoming, createdSince = []) {
  const polled = incoming.map(item => {
    const current = previous.find(value => value.id === item.id);
    return current ? newerThread(current, item) : item;
  });
  const kept = previous.filter(item => createdSince.includes(item.id) && !incoming.some(value => value.id === item.id));
  const next = kept.length ? [...kept, ...polled] : polled;
  const unchanged = next.length === previous.length && next.every((item, index) =>
    item.id === previous[index].id
    && item.version === previous[index].version
    && teamWorkKey(item) === teamWorkKey(previous[index]));
  return unchanged ? previous : next;
}
