import { useState } from 'react';
import { X } from 'lucide-react';
import { request } from './api';
import { Field, formClass } from './admin/AdminControls';
import { Input } from './components/ui/input';
import { Button } from './components/ui/button';
import { ReleaseDiff } from './ReleaseDiff';
import { userMessage } from "./api-errors.mjs";

const path = (org: string, project: string) => `/api/v1/admin/organizations/${encodeURIComponent(org)}/projects/${encodeURIComponent(project)}/source/our-git/imports`;
type ImportedRevision = { repositoryId: string; baseSha: string; commitSha: string; treeSha: string; diff: string };

export function ImportedSourceReview({ org, project, onClose }: { org: string; project: string; onClose: () => void }) {
  const [commit, setCommit] = useState('');
  const [review, setReview] = useState<ImportedRevision | null>(null);
  const [operation, setOperation] = useState(() => crypto.randomUUID());
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  async function inspect() {
    setBusy(true); setError(''); setNotice('');
    try { setReview(await request<ImportedRevision>(`${path(org, project)}/${encodeURIComponent(commit.trim() || 'current')}`)); setOperation(crypto.randomUUID()); }
    catch (failure) { setError(userMessage(failure)); }
    finally { setBusy(false); }
  }
  async function approve() {
    if (!review || busy) return;
    setBusy(true); setError('');
    try {
      await request(path(org, project), { method: 'POST', body: JSON.stringify({ operationId: operation, repositoryId: review.repositoryId, baseSha: review.baseSha, commitSha: review.commitSha, treeSha: review.treeSha }) });
      setNotice('Imported revision approved: ' + review.commitSha); setReview(null);
    } catch (failure) { setError(userMessage(failure)); }
    finally { setBusy(false); }
  }
  return <section aria-label="Imported source review" className="release-detail">
    <header className="release-detail-header">
      <div><h2>Review imported source</h2>{review && <div className="release-metadata"><code title={review.commitSha}>{review.commitSha.slice(0, 12)}</code></div>}</div>
      <div className="release-detail-actions">
        {review && <><Button variant="outline" size="sm" disabled={busy} onClick={() => { setReview(null); setError(''); }}>Choose another revision</Button><Button disabled={busy} onClick={() => void approve()}>{busy ? 'Approving…' : 'Approve imported revision'}</Button></>}
        <Button variant="ghost" size="icon-sm" disabled={busy} aria-label="Close imported source review" onClick={onClose}><X size={16} /></Button>
      </div>
    </header>
    <p className="text-sm text-muted-foreground">Approve an existing commit for release builds without merging or moving the source branch.</p>
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {notice && <p role="status" className="text-sm break-all">{notice}</p>}
    {review ? <ReleaseDiff change={{ diff: review.diff }} file={null} onFile={() => {}} />
      : <form className={formClass} onSubmit={event => { event.preventDefault(); void inspect(); }}>
        <Field label="Imported commit"><Input placeholder="Current branch revision" value={commit} onChange={event => setCommit(event.target.value)} disabled={busy} /></Field>
        <div><Button type="submit" size="sm" variant="outline" disabled={busy}>{busy ? 'Loading…' : 'Review imported revision'}</Button></div>
      </form>}
  </section>;
}
