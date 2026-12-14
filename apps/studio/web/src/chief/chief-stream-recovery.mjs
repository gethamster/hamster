import { singleFlight } from "../single-flight.mjs";
import { THREAD_ACTIVITY_FRESHNESS_MS } from "../thread-activity.mjs";

/** Maximum silence on an open stream while waiting for Chief before reconciling via snapshot. */
export const CHIEF_STREAM_WATCHDOG_MS = 45_000;

/** True when a timestamp is missing or older than `thresholdMs` relative to `now`. */
export function isStreamSilent(lastActivityAt, now, thresholdMs) {
  return lastActivityAt == null || now - lastActivityAt >= thresholdMs;
}

/**
 * Coordinates Web Chief conversation recovery across `visibilitychange`, `focus`, `online`,
 * and an inactivity watchdog while a reply is awaited.
 *
 * When a half-open or wedged NDJSON stream stays non-aborted across a tab switch or network
 * idle, `load()` alone would return early. This controller reconciles against the conversation
 * snapshot whenever a turn is waiting or contact is stale, and aborts + reconnects a silent
 * stream if the snapshot confirms the turn is still running.
 */
export function createChiefStreamRecovery({
  isHidden = () => document.hidden,
  isWaiting,
  hasActiveDelivery,
  getStream,
  getLastContactAt,
  refreshPanels,
  load,
  readSnapshot,
  openStream,
  abortStream,
  freshnessMs = THREAD_ACTIVITY_FRESHNESS_MS,
  watchdogMs = CHIEF_STREAM_WATCHDOG_MS,
  now = () => Date.now(),
  setTimer = (fn, ms) => window.setTimeout(fn, ms),
  clearTimer = id => window.clearTimeout(id),
}) {
  let stopped = false;
  let watchdogTimer = null;
  let lastStreamActivityAt = null;

  function clearWatchdog() {
    if (watchdogTimer !== null) {
      clearTimer(watchdogTimer);
      watchdogTimer = null;
    }
  }

  function scheduleWatchdog() {
    clearWatchdog();
    if (stopped || isHidden() || !isWaiting()) return;
    const currentNow = now();
    if (lastStreamActivityAt === null) lastStreamActivityAt = currentNow;
    const remaining = Math.max(0, watchdogMs - (currentNow - lastStreamActivityAt));
    watchdogTimer = setTimer(() => {
      watchdogTimer = null;
      if (stopped || isHidden() || !isWaiting() || hasActiveDelivery()) return;
      const elapsed = now() - (lastStreamActivityAt ?? 0);
      if (elapsed < watchdogMs) {
        scheduleWatchdog();
        return;
      }
      void reconcile(watchdogMs);
    }, remaining);
  }

  const runReconcile = singleFlight(async () => {
    if (stopped || isHidden() || hasActiveDelivery()) return;
    const activeStream = getStream();
    const silentAtStart = isStreamSilent(lastStreamActivityAt, now(), pendingThresholdMs);
    const conversation = await readSnapshot();
    if (stopped || !conversation || hasActiveDelivery()) return;
    const stillWaiting = isWaiting();
    const currentStream = getStream();
    if (stillWaiting && activeStream && currentStream === activeStream && !activeStream.signal.aborted && silentAtStart) {
      abortStream(activeStream);
      lastStreamActivityAt = now();
      openStream(conversation);
    } else if (!currentStream || currentStream.signal.aborted) {
      openStream(conversation);
    }
    syncWaiting();
  });

  let pendingThresholdMs = freshnessMs;
  function reconcile(thresholdMs) {
    pendingThresholdMs = Math.min(pendingThresholdMs, thresholdMs);
    return runReconcile().finally(() => {
      pendingThresholdMs = freshnessMs;
    });
  }

  function noteStreamActivity(at = now()) {
    lastStreamActivityAt = at;
    if (!stopped && !isHidden() && isWaiting()) scheduleWatchdog();
  }

  function syncWaiting() {
    if (stopped || isHidden() || !isWaiting()) {
      clearWatchdog();
      return;
    }
    if (watchdogTimer === null) scheduleWatchdog();
  }

  function resume() {
    if (stopped) return;
    if (isHidden()) {
      clearWatchdog();
      return;
    }
    refreshPanels?.();
    if (hasActiveDelivery()) return;
    const activeStream = getStream();
    if (!activeStream || activeStream.signal.aborted) {
      void load();
      syncWaiting();
      return;
    }
    const waiting = isWaiting();
    const staleContact = isStreamSilent(getLastContactAt(), now(), freshnessMs);
    if (waiting || staleContact) {
      void reconcile(freshnessMs);
      return;
    }
    syncWaiting();
  }

  function stop() {
    stopped = true;
    clearWatchdog();
  }

  return {
    resume,
    noteStreamActivity,
    syncWaiting,
    stop,
  };
}
