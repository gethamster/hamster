/** Words of a session that the page has left for a newer one, and that Studio's copy may lack:
 * the new session's words are already on the page, so each has its place after the event it
 * followed, not at the end.
 * @typedef {{ event: any, after: string | undefined }} LateWord `after` is the key of the event
 * before it; undefined when it was the first. */

/** `events` with every late word in its place. A word they already hold stays where it is.
 * @param {any[]} events
 * @param {readonly LateWord[]} late
 * @param {(event: any) => string} eventKey
 * @returns {any[]} */
export function placeLateWords(events, late, eventKey) {
  return late.reduce((placed, { event, after }) => {
    const key = eventKey(event);
    if (placed.some(item => eventKey(item) === key)) return placed;
    const at = placed.findIndex(item => eventKey(item) === after) + 1;
    return [...placed.slice(0, at), event, ...placed.slice(at)];
  }, events);
}

/** The words of `events` that `stored` lacks, each with the event it followed.
 * @param {any[]} events
 * @param {any[]} stored
 * @param {(event: any) => string} eventKey
 * @returns {LateWord[]} */
export function unstoredWords(events, stored, eventKey) {
  const known = new Set(stored.map(eventKey));
  return events.flatMap((event, index) =>
    known.has(eventKey(event)) ? [] : [{ event, after: index > 0 ? eventKey(events[index - 1]) : undefined }]);
}
