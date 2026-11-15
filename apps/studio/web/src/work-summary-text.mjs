import { recoveryNotice, redoesLostWork } from './recovery-notice.mjs';

/**
 * Text for the shared-work panel. For failed work the server's own message
 * already holds the last progress and the recovery hint, so it replaces the
 * progress in the headline instead of repeating it. Ended work that reads
 * Merged has its change merged (`team_work/attention.rs` `derive`; a merge
 * ends work that still runs as a stop does): the headline is that stage alone.
 * Below it a failed or completed session's last progress, written before the
 * merge, is named as such; a stop's progress already says why the work ended
 * and names its last progress, so it stays as it is.
 */
export function workSummaryText(work) {
  const waiting = work?.attention?.waitingFor;
  const failed = work?.state === 'failed';
  const lastProgress = failed || work?.state === 'completed';
  const retry = failed && waiting?.kind === 'failed' && waiting.message;
  const merged = ['failed', 'stopped', 'completed'].includes(work?.state) && work.attention?.stage === 'Merged';
  return {
    headline: [work?.attention?.stage, retry || merged ? null : work?.progress].filter(Boolean).join(' · '),
    detail: retry ? waiting.message : merged && work.progress ? (lastProgress ? `Last progress: ${work.progress}` : work.progress) : null,
  };
}

/** Whether the work can still be stopped: completed and stopped work has nothing left to stop. */
export function canStop(work) {
  return Boolean(work?.state) && !['completed', 'stopped'].includes(work.state);
}

/**
 * Whether a composer message goes to the thread's Chief because the work is blocked or ended
 * (`team_work.rs` `takes_composer_message`). An open question also sends it to Chief, but the
 * composer keeps its own placeholder, so it is left out here.
 */
export function messagesReachChief(work) {
  return ['stopped', 'completed', 'failed', 'blocked'].includes(work?.state)
    && !work.questions?.some(question => question.answer === null);
}

/**
 * The workspace's state, or null when there is none to show: stopped work's environment is
 * retired, so no workspace line applies to it. The runtime reports suspending when it asks to
 * pause; Studio holds that pause while a member uses the thread's preview (previewHeld), so
 * the sandbox stays up until the preview goes idle.
 */
export function workspaceLine(work) {
  const workspace = work?.workspace;
  if (!workspace || work.state === 'stopped') return null;
  if (workspace.previewHeld) return 'Preview open · pausing once it is idle';
  if (workspace.phase === 'suspended') return 'Environment paused · private draft saved';
  if (workspace.phase === 'suspending') return 'Saving draft and pausing environment…';
  return 'Environment available';
}

/**
 * The latest recovery's notice for the panel. A live one says the agent is redoing work, which
 * happens only while the work is active (`redoesLostWork`), so ended or blocked work keeps only
 * a quiet one: its own line says what a person can do.
 */
export function workRecoveryNotice(work) {
  const notice = recoveryNotice(work?.recovery);
  return notice && (notice.quiet || redoesLostWork(work)) ? notice : null;
}

/**
 * Deliveries that ran out of attempts, for the panel's "paused" lines. A failed thread's
 * continuation held for a retry after a recovery (`replacement_continuation`) was never tried,
 * so it is not paused: the failure's own line offers the retry.
 * @template {{ state: string, attempts: number }} D
 * @param {{ deliveries?: D[] } | null | undefined} work
 * @returns {D[]}
 */
export function pausedDeliveries(work) {
  return work?.deliveries?.filter(delivery => delivery.state === 'exhausted' && delivery.attempts > 0) ?? [];
}

/**
 * The Releases → Changes links from a thread to its changes, one per repository: the
 * mirror of the change's "Open thread" link. A change exists from the moment the thread
 * asks for approval, so the link does not wait for the approval.
 */
export function threadChangeLinks(projectId, work) {
  const changes = projectId ? work?.sourceChanges ?? [] : [];
  return changes.map(change => ({
    id: change.id,
    label: changes.length > 1 ? `Open change in ${change.repository}` : 'Open change',
    href: `#releases?${new URLSearchParams({ project: projectId, change: change.id })}`,
  }));
}

/**
 * The thread's own pull request, or null without one. The server sends `pullRequest` as an
 * address alone, and only an https one (`source/changes/github.rs` `address`,
 * `team_work/completion.rs` `pull_requests`).
 */
export function threadPullRequest(work) {
  return work?.pullRequest ? { label: 'Pull request', href: work.pullRequest } : null;
}
