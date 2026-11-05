// The thread timeline's line about the image each sandbox started from.
// `start` is one of `teamWork.startImages`: sandbox access's decision at
// placement, as the server recorded it. Nothing here guesses an image.

import { shortCommit } from './snapshot-state.mjs';

/** Why access refused a recorded snapshot, in plain words. */
const refusals = {
  'other-project': 'it belongs to another project',
  'no-snapshot-repository': 'this runtime has no snapshot repository',
  'not-digest-pinned': 'its image is not pinned by digest',
  'outside-repository': "its image is outside this project's snapshot repository",
  'base-not-pinned': 'the thread image it was built on is not pinned by digest',
  'thread-image-not-pinned': 'the current thread image is not pinned by digest',
  unverified: 'it did not pass the image checks',
};

function project(start) {
  return typeof start.projectName === 'string' && start.projectName.trim() ? start.projectName.trim() : 'this project';
}

/** "started from …" or "started on the plain thread image: …", without a capital. */
function started(start) {
  if (start.source === 'snapshot') {
    const commit = shortCommit(start.sourceCommit);
    const built = commit
      ? ` (built from ${typeof start.repository === 'string' && start.repository ? start.repository : 'the project repository'} @ ${commit})`
      : '';
    return `started from the ${project(start)} snapshot${built}`;
  }
  if (start.source === 'operator') return 'started from the operator-configured snapshot';
  if (start.source !== 'thread-image') return null;
  const plain = 'started on the plain thread image';
  if (start.reason === 'stale-base') return `${plain}: the snapshot is being rebuilt for the new thread image`;
  if (start.reason === 'no-snapshot') return `${plain}: ${project(start)} has no sandbox snapshot yet`;
  const refusal = refusals[start.reason];
  return refusal ? `${plain}: the recorded snapshot was refused (${refusal})` : null;
}

/** The sentence for one recorded start, or null for one this version cannot describe. */
export function startImageLine(start) {
  if (!start || typeof start !== 'object') return null;
  const line = started(start);
  if (!line) return null;
  return start.promoted ? `Moved to the Docker runtime: ${line}` : `${line[0].toUpperCase()}${line.slice(1)}`;
}

/**
 * Where each line goes in a time-ordered timeline: before the first message
 * newer than the start, or after every message (`messages.length`). Lines whose
 * time cannot be read go first. Returns `{ index, line, start }` in time order.
 */
export function startImagePlacements(messages, starts) {
  if (!Array.isArray(starts)) return [];
  return starts
    .map(start => ({ start, line: startImageLine(start), at: Date.parse(start?.at) }))
    .filter(placed => placed.line)
    .map(({ start, line, at }) => {
      if (Number.isNaN(at)) return { index: 0, line, start };
      const later = messages.findIndex(message => Date.parse(message.at) > at);
      return { index: later === -1 ? messages.length : later, line, start };
    });
}
