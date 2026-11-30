import { isRecoveryProgress, recoveryNotice, recoveryTitle, redoesLostWork } from './recovery-notice.mjs';
import { previewOpens } from './preview-line.mjs';

/**
 * Text for the shared-work panel. For failed work the server's own message
 * already holds the last progress and the recovery hint, so it replaces the
 * progress in the headline instead of repeating it. Only ended work whose
 * change is merged reads Merged (`team_work/attention.rs` `derive`; a merge
 * ends work that still runs as a stop does): the headline is that stage alone.
 * Below it progress written before the merge is named as the last progress
 * (`attention.progressBeforeMerge`); a stop's progress already says why the
 * work ended and names its last progress, so it stays as it is.
 */
export function workSummaryText(work) {
  const waiting = work?.attention?.waitingFor;
  const failed = work?.state === 'failed';
  const retry = failed && waiting?.kind === 'failed' && waiting.message;
  const merged = work?.attention?.stage === 'Merged';
  return {
    headline: [work?.attention?.stage, retry || merged ? null : shownProgress(work)].filter(Boolean).join(' · '),
    detail: retry ? waiting.message : merged && work.progress ? (work.attention.progressBeforeMerge ? `Last progress: ${work.progress}` : work.progress) : null,
  };
}

/**
 * Whether `work.progress` is the server's recovery line and the page shows the plain notice that says
 * it: the work's state has a notice (`workRecoveryNotice`) and no open preview turns the sandbox row
 * into a link without Details (`sandboxes` in `thread-artifacts.mjs`). Only then is the line left out.
 */
export function progressInNotice(work) {
  return isRecoveryProgress(work) && Boolean(workRecoveryNotice(work)) && !(work.previews ?? []).some(previewOpens);
}

/** `work.progress` for a status line, said as the recovery's title while the notice on the page holds it. */
export function shownProgress(work) {
  return progressInNotice(work) ? recoveryTitle(work.recovery) : work?.progress;
}

/** Whether the work can still be stopped: completed and stopped work has nothing left to stop. */
export function canStop(work) {
  return Boolean(work?.state) && !['completed', 'stopped'].includes(work.state);
}

/** The work states whose composer messages go to the thread's Chief: the delivery agent takes none
 * while work is blocked or ended (`team_work.rs` `wake_for_follow_up`). */
const CHIEF_STATES = ['stopped', 'completed', 'failed', 'blocked'];

/** Whether one of the thread's questions still waits for its answer: the composer text may be that
 * answer, so Chief reads it (`team_work.rs` `admit_composer_message`). */
const hasOpenQuestion = work => Boolean(work?.questions?.some(question => question.answer === null));

/**
 * Whether a composer message goes to the thread's Chief because the work is blocked or ended
 * (`team_work.rs` `takes_composer_message`). An open question also sends it to Chief, but the
 * composer keeps its own placeholder, so it is left out here.
 */
export function messagesReachChief(work) {
  return CHIEF_STATES.includes(work?.state) && !hasOpenQuestion(work);
}

/**
 * Whether the thread's delivery agent takes a message sent to the thread itself
 * (`team_work.rs` `takes_composer_message`): its work is not blocked or ended and no question is
 * open. A thread without work leaves the message with Chief. Studio refuses that agent a message
 * with files (`AGENT_TAKES_TEXT_ONLY`).
 */
export function deliveryAgentTakes(work) {
  return Boolean(work?.state) && !CHIEF_STATES.includes(work.state) && !hasOpenQuestion(work);
}

/** What Studio says when a message with files reaches a delivery agent (`team_work.rs`
 * `admit_composer_message`); the composer says it before it sends, while the files can still be removed. */
export const AGENT_TAKES_TEXT_ONLY = 'The delivery agent takes text only. Remove the files and describe them in the message.';

/**
 * The workspace's state, or null when there is none to show: stopped work's environment is
 * retired, so no workspace line applies to it. The runtime reports suspending when it asks to
 * pause; Studio holds that pause while a member uses the thread's preview (previewHeld), so
 * the sandbox stays up until the preview goes idle.
 */
export function workspaceLine(work) {
  const workspace = work?.workspace;
  if (!workspace || work.state === 'stopped') return null;
  if (workspace.previewHeld) return 'Preview in use · the delivery sandbox pauses when no one uses it';
  if (workspace.phase === 'suspended') return 'Delivery sandbox paused · private draft saved';
  if (workspace.phase === 'suspending') return 'Saving draft and pausing the delivery sandbox…';
  return 'Delivery sandbox available';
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
 * `work.pullRequest` as a link, or null without one. The server sends there the thread's own
 * pull request, else the one its summary links, as an https address alone
 * (`source/changes/github.rs` `address`, `team_work/completion.rs` `pull_requests`).
 */
export function threadPullRequest(work) {
  return work?.pullRequest ? { label: 'Pull request', href: work.pullRequest } : null;
}

export const tokens = (n) => n >= 1e6 ? `${(n / 1e6).toFixed(1)}M` : n >= 1e3 ? `${Math.round(n / 1e3)}k` : String(n);
export const money = (usd) => usd < 0.01 ? 'under $0.01' : `about $${usd.toFixed(2)}`;
export const hours = (seconds) => seconds < 3600 ? `${Math.max(1, Math.round(seconds / 60))} min` : `${(seconds / 3600).toFixed(1)} h`;
/**
 * What the thread adds to the bill (`team_work/spend.rs`): hosted model calls and environment
 * (sandbox) time, or null with neither. Only an instance the account site bills sends it.
 */
export function spendLine(work) {
  const spend = work?.spend;
  if (!spend) return null;
  const parts = [
    spend.tokens > 0 && `models ${money(spend.modelUsd)} (${tokens(spend.tokens)} tokens)`,
    spend.sandboxSeconds > 0 && `delivery sandbox ${money(spend.sandboxUsd)} (${[
      hours(spend.sandboxSeconds),
      spend.sandboxCharging === false && 'not charged yet',
      spend.sandboxPricesCurrent === false && 'current prices unavailable',
    ].filter(Boolean).join(', ')})`,
  ].filter(Boolean);
  return `Cost on your bill: ${money(spend.billedUsd)} · ${parts.join(' · ')} · estimate`;
}
