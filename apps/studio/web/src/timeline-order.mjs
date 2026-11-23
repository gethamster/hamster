// What sits between two of a thread's messages (timeline lines, app previews, media cards), in the
// order it happened. Each kind is placed among the messages by its own time (`timelineIndex`); this
// orders the entries that share a place, so a screenshot shared before a change was raised reads
// before it instead of after every line.

/**
 * `entries` (each with `at`) in time order. Entries at the same time keep the order given (lines,
 * then previews, then media); one without a readable time stays right after the entry before it.
 */
export function inTimeOrder(entries) {
  let last = -Infinity;
  return entries
    .map((entry, order) => {
      const time = Date.parse(entry?.at ?? '');
      if (!Number.isNaN(time)) last = time;
      return { entry, order, time: Number.isNaN(time) ? last : time };
    })
    .sort((a, b) => a.time - b.time || a.order - b.order)
    .map(({ entry }) => entry);
}
