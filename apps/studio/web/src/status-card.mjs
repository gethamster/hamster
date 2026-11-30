import { shownProgress } from './work-summary-text.mjs';

/** What `readThreadActivity` appends to a label it could not refresh (`thread-activity.mjs`). */
export const STALE_SUFFIX = ' · Status may be out of date';

/**
 * The open thread's status line as a card, from fields only: the attention state as a badge,
 * the progress as written, and, once delivered, the newest result's `delivered` title and
 * repositories (`team_work/completion.rs` `delivered`) and the checks it cites. Built only when
 * the label is this stage with progress, so it never disagrees with the label the list and
 * Chief show; null keeps a plain line. The agent sends `delivered` from level 8 of
 * studio-agent-api; an older agent's result has none, and the card shows its progress.
 * @param {string} label
 * @param {import('./thread-shapes').TeamWorkStatus | undefined} work
 * @returns {{ state: string, stage: string, title: string, body: string | null,
 *   repositories: { name: string, branch: string, commit: string, pullRequest: string | null }[],
 *   checks: { command: string, passed: boolean }[], stale: boolean } | null}
 */
export function statusCard(label, work) {
  const stage = work?.attention?.stage;
  const progress = shownProgress(work);
  if (!label || !stage || !progress) return null;
  const stale = label.endsWith(STALE_SUFFIX);
  const base = stale ? label.slice(0, -STALE_SUFFIX.length) : label;
  if (!base.startsWith(`${stage} · `)) return null;
  const result = work.state === 'completed' ? work.results?.at(-1) : null;
  const delivered = result?.delivered;
  return {
    // Stopped work reads Done in the list's filter; on its own card it says what happened.
    // Needs you names why (the stage, such as Review needed), so the person sees what to do.
    state: work.state === 'stopped' ? 'Stopped' : work.attention.state === 'Needs you' ? stage : work.attention.state,
    stage,
    // Without a delivered title the progress is the title, clamped to a line until expanded.
    title: delivered?.title ?? progress,
    body: delivered?.title ? delivered.details ?? progress : null,
    repositories: (delivered?.repositories ?? []).map(repository => ({ ...repository, commit: repository.commit.slice(0, 7) })),
    checks: (result?.validationRuns ?? [])
      .filter(run => Array.isArray(run.command) && run.command[0] !== 'system')
      .map(run => ({ command: run.command.join(' '), passed: run.exitCode === 0 })),
    stale,
  };
}
