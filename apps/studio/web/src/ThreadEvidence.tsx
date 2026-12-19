import { useEffect, useState } from 'react';
import { Button } from './components/ui/button';
import { LoadingPulse } from './components/LoadingPulse';
import { EvidenceSection } from './EvidenceSection';
import { VerdictEvidence, VerdictMode } from './VerdictEvidence';
import { changeTarget } from './evidence.mjs';
import { loadChange, type ReleaseChange } from './release-changes';
import type { ThreadDetail } from './thread-shapes';
import { userMessage } from './api-errors.mjs';

/** Read the selected change under the viewer's own grants, even for a thread shared by several teams. */
export function ThreadEvidence({ thread }: { thread: ThreadDetail }) {
  const [selected, setSelected] = useState('');
  const changes = thread.teamWork?.sourceChanges ?? [];
  const current = changes.find(c => c.id === selected) ?? changes[0];
  const [change, setChange] = useState<ReleaseChange | null>(null);
  const [error, setError] = useState('');
  const [cycle, setCycle] = useState(0);
  const id = current?.id;
  const { orgId, projectId } = thread;
  useEffect(() => {
    setChange(null);
    setError('');
    if (!id || !projectId) return;
    const controller = new AbortController();
    loadChange(orgId, projectId, id, controller.signal).then(value => {
      if (!controller.signal.aborted) setChange(value);
    }).catch(failure => { if (!controller.signal.aborted) setError(userMessage(failure)); });
    return () => controller.abort();
  }, [orgId, projectId, id, current?.headSha, current?.state, thread.teamWork?.updatedAt, cycle]);
  if (!projectId) return null;
  const verdict = change?.checks?.find(c => c.reportOnly);
  const stale = !!change && (!!change.latestChangeId || (!!current?.headSha && current.headSha !== change.headSha));
  const target = change && changeTarget(change.id) || `thread:${thread.id}`;
  const media = <EvidenceSection key={target} orgId={orgId} projectId={projectId} target={target}
    headSha={change?.headSha} asScreenshots={!!verdict} />;
  return <section aria-label="Thread evidence" className="@container grid min-w-0 gap-3">
    <h2 className="text-sm font-medium">Thread evidence</h2>
    {changes.length > 1 && <div className="flex flex-wrap gap-2">
      {changes.map(c => <Button key={c.id} size="sm" variant={c.id === id ? 'secondary' : 'ghost'}
        aria-pressed={c.id === id} className="max-w-full" onClick={() => setSelected(c.id)}><span className="truncate">{c.title || c.repository}</span></Button>)}
    </div>}
    {error ? <div role="alert" className="grid gap-2 text-sm">{error}<Button className="w-fit" variant="outline" onClick={() => setCycle(n => n + 1)}>Try again</Button></div>
      : id && change?.id !== id ? <LoadingPulse label="Loading evidence…" /> : <>
      {change && verdict ? <VerdictEvidence key={change.id + change.headSha} change={change} project={projectId}
        screenshots={0} stale={stale}>{media}</VerdictEvidence> : media}
      {verdict && <VerdictMode project={projectId} enforce={verdict.verdictMode === 'enforce'} />}
    </>}
  </section>;
}
