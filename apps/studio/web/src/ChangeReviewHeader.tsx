import { Ban, Check, GitMerge, X } from 'lucide-react';
import { Badge } from './components/ui/badge';
import { Button } from './components/ui/button';
import { changeLabels } from './change-labels.mjs';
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
  return <header className="release-detail-header">
    <div className="min-w-0"><h2>{change.title}</h2><div className="release-metadata">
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
