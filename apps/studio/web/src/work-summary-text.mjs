/**
 * Text for the shared-work panel. For failed work the server's own message
 * already holds the last progress and the recovery hint, so it replaces the
 * progress in the headline instead of repeating it.
 */
export function workSummaryText(work) {
  const waiting = work?.attention?.waitingFor;
  const failed = work?.state === 'failed' && waiting?.kind === 'failed' && waiting.message;
  return {
    headline: [work?.attention?.stage, failed ? null : work?.progress].filter(Boolean).join(' · '),
    detail: failed ? waiting.message : null,
  };
}
