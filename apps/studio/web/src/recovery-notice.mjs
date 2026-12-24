// What people are told after a thread's delivery sandbox was recovered (RECOVER-01).
// `recovery` is `teamWork.recovery` from thread status; the server owns every measurement.

const seconds = n => `${n} ${n === 1 ? 'second' : 'seconds'}`;

/** What happened to the sandbox, in a few words: the notice's title and the timeline's line for the new sandbox. */
export const recoveryTitle = recovery => recovery.moved ? 'Moved to Docker'
  : recovery.restarted ? 'Delivery sandbox restarted'
  : recovery.filesCopied ? 'Delivery sandbox moved' : 'Delivery sandbox replaced';

/**
 * The whole progress line the server writes while a recovery's continuation waits (`Fold::progress` in
 * `team_work/recovery.rs`): its opening, the earlier losses it folds in, its outcomes and the capture window.
 */
const RECOVERY_PROGRESS = /^Delivery sandbox (?:replaced after provider-confirmed loss of generation \d+|restarted in place after generation \d+ stopped serving|moved to a new sandbox after generation \d+)(?:, following the earlier (?:loss of generation \d+|losses of generations \d+(?:, \d+)+))?; .*\. Capture window: .* bound\.$/;
/**
 * The line of a planned move to Docker (`Fold::move_progress`): a move, not a loss, so it has no
 * capture window unless it folds in an earlier loss.
 */
const MOVE_PROGRESS = /^Delivery sandbox moved to Docker after generation \d+(?:; .*\.|, following the earlier (?:loss of generation \d+|losses of generations \d+(?:, \d+)+); .*\. Capture window: .* bound\.)$/;

/** Whether `work.progress` is still that line. */
export function isRecoveryProgress(work) {
  const progress = work?.progress ?? '';
  return Boolean(work?.recovery) && (RECOVERY_PROGRESS.test(progress) || MOVE_PROGRESS.test(progress));
}

/** How the agent goes on after a move to Docker: with its files, from saved code, or after a look. */
const movedFiles = recovery => recovery.filesUnknown ? 'It is not known if its files came along. The agent is checking what is there.'
  : recovery.filesCopied && !recovery.checkpointSavedAt ? 'Its files were copied. The agent continues there.'
  : 'The agent continues there from its last saved code.';

/** Plain notice lines for the latest recovery, or null when there is none. */
export function recoveryNotice(recovery) {
  if (!recovery) return null;
  // A planned move to Docker is not a loss: a plain line, never a warning.
  // It names the Docker command that asked for it, when the sandbox recorded one.
  if (recovery.moved && !recovery.filesLost) {
    const because = recovery.trigger ? `Moved because the agent ran: ${recovery.trigger}. ` : '';
    return { quiet: true, title: 'Moved to Docker', detail: because + (recovery.reconciledAt
      ? 'Validation was rerun in the delivery sandbox that can run Docker.'
      : `The delivery sandbox moved to one that can run Docker. ${movedFiles(recovery)}`) };
  }
  if (recovery.reconciledAt) {
    return { quiet: true, title: 'Delivery sandbox recovered', detail: 'Validation was rerun in the recovered delivery sandbox.' };
  }
  const title = recoveryTitle(recovery);
  const window = recovery.captureWindowSeconds;
  let detail;
  // The recovery is the fold the agent was told: an earlier loss the notice also covers can
  // leave files gone, or code restored to a checkpoint, even when the latest change was a restart in place.
  if (recovery.filesLost) {
    detail = 'A delivery sandbox was lost without a code checkpoint, so its files could not be recovered. The agent is re-establishing them.';
  } else if (recovery.filesUnknown) {
    detail = 'It is not known if the files of the earlier delivery sandbox came along. The agent is checking what is there.';
  } else if (recovery.filesCopied && !recovery.checkpointSavedAt) {
    detail = 'Its files were copied to the new delivery sandbox; the step in progress was interrupted. The agent is continuing from there.';
  } else if (recovery.restarted && !recovery.checkpointSavedAt) {
    detail = 'Files were kept; the step in progress was interrupted. The agent is continuing from there.';
  } else if (window == null) {
    detail = 'How much work was lost could not be measured, so some work may need redoing. The agent is checking what the restored code contains.';
  } else if (recovery.withinBound) {
    detail = `Code was restored to a checkpoint from about ${seconds(window)} before the loss. The agent is redoing the work after that.`;
  } else {
    detail = `Code was restored to a checkpoint from about ${seconds(window)} before the loss, longer than the ${seconds(recovery.captureBoundSeconds)} we aim for. The agent is redoing the work after that.`;
  }
  return { quiet: false, title, detail };
}

/**
 * Whether the agent may still be redoing lost work: only while the work is active. Ended work
 * (failed, completed or stopped, the server's `ENDED` in `team_work.rs`) redoes nothing, and
 * neither does blocked work: a recovery keeps it blocked unless a spent retry budget blocked it,
 * and that it moves to `queued` (`replacement_continuation` in `team_work/minion.rs`). So a
 * recovery shown on such work makes no promise: the shared-work panel shows only a quiet
 * (reconciled) notice, and the divider states only what was lost. A retry makes it active again.
 */
export function redoesLostWork(work) {
  return !['blocked', 'failed', 'completed', 'stopped'].includes(work?.state);
}

/** The divider's words: what was lost, and, while the work is active, that it is being redone. */
export function recoveryDividerText(work) {
  if (work?.recovery?.moved && !work.recovery.filesLost) {
    return redoesLostWork(work)
      ? 'Work after this point was not carried to the Docker sandbox and is being redone.'
      : 'Work after this point was not carried to the Docker sandbox.';
  }
  return redoesLostWork(work)
    ? 'Work after this point was lost with the old delivery sandbox and is being redone.'
    : 'Work after this point was lost with the old delivery sandbox.';
}

/**
 * Index of the first message newer than the restored code and not newer than the loss it
 * recovered from, where the divider goes; -1 when nothing can be placed. That loss is
 * `restoreLostAt`: after a folded restore and a later restart, work done between the two
 * was kept. Messages carry `at`, not the environment generation (conversation and
 * environment generations are numbered apart), so placement is by time. Nothing is
 * marked when no checkpoint was restored (an in-place restart alone, or an unmeasured window).
 */
export function recoveryDividerIndex(messages, recovery) {
  if (!recovery?.checkpointSavedAt) return -1;
  const saved = Date.parse(recovery.checkpointSavedAt);
  const lost = Date.parse(recovery.restoreLostAt);
  if (Number.isNaN(saved) || Number.isNaN(lost)) return -1;
  return messages.findIndex(m => {
    const at = Date.parse(m.at);
    return at > saved && at <= lost;
  });
}
