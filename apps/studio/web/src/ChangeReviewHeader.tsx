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
  const showVerdict = (change.state === 'available' || change.state === 'pending') && change.checks?.some(check => check.reportOnly);
  const status = showVerdict ? <VerdictFooter change={change} stale={stale} /> : <ChangeStatus state={change.state} />;
  return <DocumentReviewActions separateStatus={showVerdict} status={status} label="Change review actions"
    canDecide={false} disabled={busy} pending={busy} reason={null} error=""
    onDecide={action => action === 'accept' ? (acceptable ? onAccept() : onApprove()) : onReject?.()}
    actions={<>
    {change.canReject && onReject && <Button size="sm" variant="outline" disabled={busy} onClick={onReject}>Reject</Button>}
    {change.canApprove ? <Button size="sm" disabled={busy} onClick={onApprove}>{busy ? 'Approving…' : 'Approve and merge'}</Button>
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
    {summary && description && <div className="change-description mt-1 max-w-prose text-sm text-foreground"><MarkdownView compact frontmatter={false} content={description} /></div>}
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
