/** A poll that skips a call while its previous request is still pending, so a request slower
 * than the poll interval is not sent again until it answers: the browser holds a repeated GET
 * behind the pending one and sends the held ones together. Make one per effect run: cleanup
 * aborts that run's request, and the next run's guard is not held behind it.
 * @param {() => Promise<unknown>} work
 * @returns {() => Promise<void>} */
export function singleFlight(work) {
  let pending = false;
  return async () => {
    if (pending) return;
    pending = true;
    try { await work(); } finally { pending = false; }
  };
}
