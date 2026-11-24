import { Ban, Check, GitMerge, X } from 'lucide-react';
import { Badge } from './components/ui/badge';
import { Button } from './components/ui/button';
import { changeLabels } from './change-labels.mjs';
import { changeDescription, releaseTitle } from './change-title.mjs';
import { MarkdownView } from './MarkdownView';
import { repositoryLabel } from './repository-label.mjs';
import type { ReleaseChange } from './release-changes';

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
  return <header className="release-detail-header">
    <div className="min-w-0"><h2>{title}</h2>
      {thread && <p className="change-thread m-0 mt-1 text-sm text-muted-foreground">on {change.threadId
        ? <a className="text-foreground underline decoration-border underline-offset-3 hover:decoration-current" href={`#thread=${encodeURIComponent(change.threadId)}`}>{thread}</a>
        : thread}</p>}
      {description && <div className="change-description mt-2 max-w-prose text-sm text-foreground"><MarkdownView compact frontmatter={false} content={description} /></div>}
      <div className="release-metadata">
      <span title={change.repository}>{repositoryLabel(change.repository)}</span><span>{change.branch} → {change.baseBranch}</span>
      {change.author && <span>{change.author}</span>}<code title={change.headSha}>{change.headSha.slice(0, 12)}</code>
      {change.mergeSha && <span>Merged as <code title={change.mergeSha}>{change.mergeSha.slice(0, 12)}</code></span>}
    </div></div>
    <div className="release-detail-actions">
      <Badge variant={change.state === 'held' ? 'destructive' : 'secondary'}>{changeLabels[change.state]}</Badge>
      {change.canApprove ? <Button disabled={busy} onClick={onApprove}><GitMerge />{busy ? 'Approving…' : 'Approve and merge'}</Button>
        : acceptable && <Button disabled={busy} onClick={onAccept}><Check />{busy ? 'Accepting…' : 'Accept'}</Button>}
      {change.canReject && onReject && <Button variant="outline" disabled={busy} onClick={onReject}><Ban />Reject</Button>}
      <Button variant="ghost" size="icon-sm" aria-label="Close review" disabled={busy} onClick={onClose}><X size={16} /></Button>
    </div>
  </header>;
}
