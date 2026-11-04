// A delivery thread's team work (state, progress, questions, results) changes without bumping
// the thread's version, so a poll must compare it too or an open page never sees work finish.
const teamWorkKey = item => JSON.stringify(item.teamWork ?? null);

/** The thread list after a poll: the incoming threads, except one the page already holds at a
 * newer version, and the previous list itself when nothing changed (so nothing re-renders). */
export function mergeThreadList(previous, incoming) {
  const next = incoming.map(item => {
    const current = previous.find(value => value.id === item.id);
    return current && current.version > item.version ? current : item;
  });
  const unchanged = next.length === previous.length && next.every((item, index) =>
    item.id === previous[index].id
    && item.version === previous[index].version
    && teamWorkKey(item) === teamWorkKey(previous[index]));
  return unchanged ? previous : next;
}
