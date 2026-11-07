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

/** Whether the work can still be stopped: completed and stopped work has nothing left to stop. */
export function canStop(work) {
  return Boolean(work?.state) && !['completed', 'stopped'].includes(work.state);
}

/**
 * The workspace's state. The runtime reports suspending when it asks to pause;
 * Studio holds that pause while a member uses the thread's preview (previewHeld),
 * so the sandbox stays up until the preview goes idle.
 */
export function workspaceLine(workspace) {
  if (!workspace) return null;
  if (workspace.previewHeld) return 'Preview open · pausing once it is idle';
  if (workspace.phase === 'suspended') return 'Workspace paused · private draft saved';
  if (workspace.phase === 'suspending') return 'Saving draft and pausing workspace…';
  return 'Workspace available';
}
