/**
 * Where a line recorded at `at` goes in a time-ordered timeline: before the first
 * message newer than it, or after every message (`messages.length`). A line whose
 * time cannot be read goes first.
 */
export function timelineIndex(messages, at) {
  const time = Date.parse(at);
  if (Number.isNaN(time)) return 0;
  const later = messages.findIndex(message => Date.parse(message.at) > time);
  return later === -1 ? messages.length : later;
}
