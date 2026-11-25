import { Ban, Check, GitMerge, X } from 'lucide-react';
import { Button } from './components/ui/button';
import { changeDescription, releaseTitle } from './change-title.mjs';
import { MarkdownView } from './MarkdownView';
import { repositoryLabel } from './repository-label.mjs';
import type { ReleaseChange } from './release-changes';
import { ChangeStatus, CommitId, DetailHeader, DetailTitle, MetaLine } from './release-parts';

/**
 * The head of a change review: what the change is, where it stands, and the one step the reader may take on it. A
 * merged change names its merge commit. `acceptable` offers Accept where approval is not the reader's step;
 * `onReject` is absent while the reader confirms a rejection below.
 */
export function ChangeReviewHeader({ change, busy, acceptable, onApprove, onAccept, onReject, onClose }: {
  change: ReleaseChange; busy: boolean; acceptable: boolean;
  onApprove: () => void; onAccept: () => void; onReject?: () => void; onClose: () => void;
}) {
  const { title, thread } = releaseTitle(change);
  const description = changeDescription(change);
  return <DetailHeader actions={<>
    <ChangeStatus state={change.state} />
    {change.canApprove ? <Button size="sm" disabled={busy} onClick={onApprove}><GitMerge />{busy ? 'Approving…' : 'Approve and merge'}</Button>
      : acceptable && <Button size="sm" disabled={busy} onClick={onAccept}><Check />{busy ? 'Accepting…' : 'Accept'}</Button>}
    {change.canReject && onReject && <Button size="sm" variant="outline" disabled={busy} onClick={onReject}><Ban />Reject</Button>}
    <Button variant="ghost" size="icon-sm" aria-label="Close review" disabled={busy} onClick={onClose}><X /></Button>
  </>}>
    <DetailTitle>{title}</DetailTitle>
    {thread && <p className="change-thread m-0 text-sm text-muted-foreground">on {change.threadId
      ? <a className="text-foreground underline decoration-border underline-offset-3 hover:decoration-current" href={`#thread=${encodeURIComponent(change.threadId)}`}>{thread}</a>
      : thread}</p>}
    {description && <div className="change-description mt-1 max-w-prose text-sm text-foreground"><MarkdownView compact frontmatter={false} content={description} /></div>}
    <MetaLine className="mt-1">
      <span title={change.repository}>{repositoryLabel(change.repository)}</span>
      <span>{change.branch} → {change.baseBranch}</span>
      {change.author && <span>{change.author}</span>}
      <CommitId sha={change.headSha} length={12} />
      {change.mergeSha && <span>Merged as <CommitId sha={change.mergeSha} length={12} /></span>}
    </MetaLine>
  </DetailHeader>;
}
