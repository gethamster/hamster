import { useState } from 'react';
import { verdictDisplay } from './verdict-display';
import { ConfirmInline } from './components/ConfirmInline';
import { VerdictFooter } from './VerdictEvidence';
import { Button } from './components/ui/button';
import { changeDescription, releaseTitle } from './change-title.mjs';
import { MarkdownView } from './MarkdownView';
import { repositoryLabel } from './repository-label.mjs';
import type { ReleaseChange } from './release-changes';
import { ChangeStatus, CommitId, DetailTitle, MetaLine } from './release-parts';
import { DocumentReviewActions } from './components/DocumentReviewActions';
import { threadUrl } from './navigation.mjs';

/**
 * The shared review footer: where a change stands and the step the reader may take on it.
 * `acceptable` offers Accept where approval is not the reader's step;
 * `onReject` is absent while the reader confirms a rejection below.
 */
export function ChangeReviewActions({ change, busy, acceptable, stale = false, onApprove, onAccept, onReject }: {
  change: ReleaseChange; busy: boolean; acceptable: boolean; stale?: boolean;
  onApprove: () => void; onAccept: () => void; onReject?: () => void;
}) {
  const [confirm, setConfirm] = useState<string | null>(null);
  const { fixes, blocked, enforce } = verdictDisplay(change, stale);
  const warning = fixes === 1 ? '1 fix still running' : `${fixes} fixes still running`;
  const showVerdict = (change.state === 'available' || change.state === 'pending') && change.checks?.some(check => check.reportOnly);
  const status = showVerdict ? <VerdictFooter change={change} stale={stale} /> : <span className="inline-flex flex-wrap items-center gap-x-2 gap-y-0.5">
    <ChangeStatus change={change} />
    {change.checksWait?.detail && <span className="text-xs text-muted-foreground">{change.checksWait.detail}</span>}
  </span>;
  const merge = !stale && !enforce && change.verdict?.run?.current_commit === change.headSha ? change.verdict.merge : undefined;
  const followUp = change.state === 'merged' && merge?.merged ? merge.follow_up_thread : undefined;
  const target = followUp?.url.match(/^\/threads\/([a-f0-9]{8}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{12})$/i)?.[1];
  const count = followUp?.obligations.length ?? 0;
  const consequence = merge?.on_merge === 'chief_stops_fixes_and_opens_follow_up_thread'
    ? `Chief stops the ${fixes} ${fixes === 1 ? 'fix and opens a follow-up thread for it' : 'fixes and opens a follow-up thread for them'}.`
    : `${warning} on this revision.`;
  const prompt = showVerdict && fixes > 0 && !blocked && change.canApprove && confirm === change.headSha;
  return <DocumentReviewActions
    extra={prompt ? <ConfirmInline label="Merge now?" message={`Merge now? ${consequence}`} confirmLabel="Merge" busy={busy}
      onCancel={() => setConfirm(null)} onConfirm={() => { setConfirm(null); onApprove(); }} />
      : target && count > 0 ? <p className="text-xs text-muted-foreground">Chief opened a <a className="text-foreground underline decoration-border underline-offset-3 hover:decoration-current" href={threadUrl({thread:target})}>follow-up thread</a> for {count} {count === 1 ? 'obligation' : 'obligations'}.</p>
      : showVerdict && blocked ? <p className="text-xs text-muted-foreground">This release can't merge until the contract passes.</p>
      : change.checksWait && !change.checksWait.canApprove ? <p className="text-xs text-muted-foreground">Someone with Merge Git approves and merges this change after its checks pass.</p> : undefined}
    separateStatus={showVerdict} status={status} label="Change review actions"
    canDecide={false} disabled={busy} pending={busy} reason={null} error=""
    onDecide={action => action === 'accept' ? (acceptable ? onAccept() : onApprove()) : onReject?.()}
    actions={<>
    {showVerdict && !blocked && fixes > 0 && <span className="text-xs text-muted-foreground">{warning}</span>}
    {change.canReject && onReject && <Button size="sm" variant="outline" disabled={busy} onClick={onReject}>Reject</Button>}
    {change.canApprove ? <Button size="sm" disabled={busy || blocked || prompt} onClick={() => fixes ? setConfirm(change.headSha) : onApprove()}>{busy ? 'Approving…' : 'Approve and merge'}</Button>
      : change.checksWait?.canApprove ? <Button size="sm" disabled>Approve and merge</Button>
      : acceptable && <Button size="sm" disabled={busy} onClick={onAccept}>{busy ? 'Accepting…' : 'Accept'}</Button>}
  </>} />;
}

/** The document-like change heading leaves its review actions in the shared footer. */
export function ChangeReviewHeader({ change, summary = true }: { change: ReleaseChange; summary?: boolean }) {
  const { title, thread } = releaseTitle(change);
  const description = changeDescription(change);
  return <header className="grid min-w-0 gap-3 px-2">
    <DetailTitle>{title}</DetailTitle>
    {summary && (thread || change.threadId) && <p className="change-thread m-0 text-sm text-muted-foreground">{thread && 'on '}{change.threadId
      ? <a className="text-foreground underline decoration-border underline-offset-3 hover:decoration-current" href={threadUrl({ thread: change.threadId })}>{thread || 'View thread'}</a>
      : thread}</p>}
    {summary && description && <div className="change-description mt-1 min-w-0 max-w-prose text-sm text-foreground"><MarkdownView compact frontmatter={false} content={description} /></div>}
  </header>;
}

/** Revision facts belong with the diff they identify. */
export function ChangeReviewFacts({ change }: { change: ReleaseChange }) {
  return <MetaLine>
      <span title={change.repository}>{repositoryLabel(change.repository)}</span>
      <span>{change.branch} → {change.baseBranch}</span>
      {change.author && <span>{change.author}</span>}
      <CommitId sha={change.headSha} length={12} />
      {change.mergeSha && <span>Merged as <CommitId sha={change.mergeSha} length={12} /></span>}
      {!!change.previousHeads?.length && <span>Earlier heads: {change.previousHeads.map((head, i) => <span key={head.headSha}>{i > 0 && ', '}<CommitId sha={head.headSha} length={12} />{head.rewritten && ' (history rewritten)'}</span>)}</span>}
  </MetaLine>;
}
