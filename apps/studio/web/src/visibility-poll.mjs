import { singleFlight } from './single-flight.mjs';

/**
 * Shared visibility-aware polling loop for periodic Studio reads.
 * - Clears its interval timer while `document.hidden` is true so hidden tabs do zero background work.
 * - Immediately runs a refresh and restarts the interval on `visibilitychange` when returning to the tab.
 * - Guards every execution with `singleFlight` so overlapping in-flight fetches never pile up.
 * @param {{
 *   intervalMs: number,
 *   poll?: boolean,
 *   immediate?: boolean,
 *   run: (signal: AbortSignal) => Promise<void> | void,
 *   onHide?: () => void,
 * }} options
 * @returns {{ stop: () => void, trigger: () => void }}
 */
export function createVisibilityPoller({ intervalMs, poll = true, immediate = true, run, onHide }) {
  const controller = new AbortController();
  const execute = singleFlight(() => Promise.resolve(run(controller.signal)));
  /** @type {number | undefined} */
  let timer;
  let stopped = false;

  const stopTimer = () => {
    if (timer !== undefined) {
      window.clearInterval(timer);
      timer = undefined;
    }
  };

  const trigger = () => {
    if (stopped || document.hidden) return;
    void execute();
  };

  const startTimer = () => {
    if (!poll || stopped || document.hidden || timer !== undefined) return;
    timer = window.setInterval(trigger, intervalMs);
  };

  const onVisibilityChange = () => {
    if (stopped) return;
    if (document.hidden) {
      stopTimer();
      onHide?.();
    } else {
      trigger();
      startTimer();
    }
  };

  if (!document.hidden) {
    if (immediate) trigger();
    startTimer();
  }

  document.addEventListener('visibilitychange', onVisibilityChange);

  const stop = () => {
    if (stopped) return;
    stopped = true;
    stopTimer();
    controller.abort();
    document.removeEventListener('visibilitychange', onVisibilityChange);
  };

  return { stop, trigger };
}

/**
 * Convenience wrapper around `createVisibilityPoller` when only the cleanup callback is needed.
 * @param {Parameters<typeof createVisibilityPoller>[0]} options
 * @returns {() => void}
 */
export function startVisibilityPoll(options) {
  return createVisibilityPoller(options).stop;
}
