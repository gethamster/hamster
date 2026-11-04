import { useEffect, useRef, useState } from 'react';
import { GitMerge, RefreshCw } from 'lucide-react';
import { Button, buttonVariants } from './components/ui/button';
import { DetailRow } from './components/DetailRow';
import { DividedList } from './components/DividedList';
import { loadSourceMerges, refreshSourceMerges, type SourceMerge } from './source';

export function SourceMerges({ orgId, projectId, repositories }: { orgId: string; projectId: string; repositories: Record<string,string> }) {
  const [revisions, setRevisions] = useState<SourceMerge[]>([]);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const mounted = useRef(true);
  const refreshRequest = useRef<AbortController | null>(null);
  useEffect(() => {
    mounted.current = true;
    const controller = new AbortController();
    setLoading(true); setBusy(false); setError(''); setNotice(''); setRevisions([]);
    loadSourceMerges(orgId,projectId,controller.signal).then(data=>{
      if(!controller.signal.aborted)setRevisions(data.revisions);
    }).catch(failure=>{
      if(!controller.signal.aborted)setError((failure as Error).message);
    }).finally(()=>{if(!controller.signal.aborted)setLoading(false);});
    return ()=>{mounted.current=false;controller.abort();refreshRequest.current?.abort();};
  },[orgId,projectId]);
  async function refresh() {
    if(busy)return;
    const controller = new AbortController();
    refreshRequest.current=controller;
    setBusy(true);setError('');setNotice('');
    try {
      const result=await refreshSourceMerges(orgId,projectId,controller.signal);
      const data=await loadSourceMerges(orgId,projectId,controller.signal);
      if(mounted.current && !controller.signal.aborted){
        setRevisions(data.revisions);
        if(result.unavailableRepositories.length)setError('Some repositories could not be checked. Retry to refresh them.');
        else setNotice('Merge history refreshed.');
      }
    } catch(failure){if(mounted.current && !controller.signal.aborted)setError((failure as Error).message);}
    finally{if(mounted.current && !controller.signal.aborted)setBusy(false);}
  }
  return <section aria-label="Recent source merges" aria-busy={loading || busy} className="grid gap-2">
    <div className="flex items-center justify-between gap-3">
      <h4 className="text-sm font-medium">Recent merges</h4>
      <Button type="button" variant="ghost" size="sm" disabled={loading || busy} onClick={()=>void refresh()}><RefreshCw size={14} />Refresh merges</Button>
    </div>
    <p className="text-xs text-muted-foreground">Merged source revisions are recorded independently of release builds.</p>
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {notice && <p role="status" className="text-sm">{notice}</p>}
    {loading && <p role="status" className="text-sm text-muted-foreground">Loading merges…</p>}
    {!loading && !revisions.length && <p className="text-sm text-muted-foreground">No merged revisions recorded yet.</p>}
    {!!revisions.length && <DividedList>{revisions.map(revision=>{
      const repository=repositories[revision.repositoryId];
      const url=revision.provider==='github' && repository && repository.split('/').length===2 ? `https://github.com/${repository.split('/').map(encodeURIComponent).join('/')}/commit/${encodeURIComponent(revision.commitSha)}` : undefined;
      return <DetailRow key={revision.id} icon={<GitMerge size={16}/>} title={repository ?? revision.repositoryId}
        meta={`${revision.branchRef.replace(/^refs\/heads\//,'')} · ${revision.commitSha.slice(0,12)} · ${new Date(revision.mergedAt).toLocaleString()}`}
        actions={url && <a href={url} target="_blank" rel="noreferrer" className={buttonVariants({variant:'ghost',size:'sm'})}>Open commit</a>}/>;
    })}</DividedList>}
  </section>;
}
