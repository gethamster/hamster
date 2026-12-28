// @ts-check
// A message to a sleeping workspace is stored in the thread and wakes the workspace, and is
// refused until the workspace is there. The page sends it again by itself: the same operation ID
// and body, so it is stored once and delivered once.

/** How long a message is sent again, from its first send. After that Retry is the person's. */
export const STARTING_LIMIT_MS = 90_000;

/** The server stored the message and waits for the workspace.
 * @param {any} error */
const waitsForStart = error => error?.stored === true && error.code === 'workspace_starting';

/** A workspace that slept is back in seconds, so the first repeats come fast.
 * @param {number} repeats */
const pauseBefore = repeats => repeats < 5 ? 1_000 : repeats < 10 ? 2_000 : 5_000;

const CLOCK = {
  now: () => Date.now(),
  /** @param {number} ms */
  pause: ms => new Promise(resolve => { setTimeout(resolve, ms); }),
};

/** Sends, and sends again while the answer says that the workspace starts. From the first such
 * answer on, a lost answer or a server error is no reason to stop; an answer below 500 is. At the
 * limit, or once the message is no longer `wanted`, it rejects with the last starting answer.
 * @template T
 * @param {() => Promise<T>} send
 * @param {{ wanted?: () => boolean, clock?: { now: () => number, pause: (ms: number) => Promise<unknown> } }} [options]
 * @returns {Promise<T>} */
export async function sendWhileStarting(send, { wanted = () => true, clock = CLOCK } = {}) {
  const limit = clock.now() + STARTING_LIMIT_MS;
  /** @type {any} */
  let starting = null;
  for (let repeats = 0; ; repeats++) {
    try {
      return await send();
    } catch (cause) {
      const error = /** @type {any} */ (cause);
      if (waitsForStart(error)) starting = error;
      else if (!starting || (typeof error?.status === 'number' && error.status < 500)) throw error;
    }
    const pause = pauseBefore(repeats);
    if (clock.now() + pause > limit) throw starting;
    await clock.pause(pause);
    if (!wanted()) throw starting;
  }
}
