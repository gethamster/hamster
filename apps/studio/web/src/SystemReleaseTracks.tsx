import { useEffect, useMemo, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { ArrowRight, Check, Circle, X } from 'lucide-react';
import { request } from './api';
import { useAuth } from './auth/AuthBoundary';
import { Button } from './components/ui/button';
import { EmptyList } from './components/EmptyList';
import { DetailRow } from './components/DetailRow';
import { StatusPill } from './components/StatusPill';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from './components/ui/table';
import { DividedList } from './components/DividedList';
import { LoadingPulse } from './components/LoadingPulse';
import { EvidenceDisclosure } from './components/EvidenceDisclosure';
import { CommitId, DetailHeader, ReleaseNotice, SectionTitle } from './release-parts';
import { failedReadOutcome, userMessage } from "./api-errors.mjs";
import { systemReleasesKey } from './workspace-query-keys.mjs';
import { dateAndTime } from './reader-dates.mjs';
type Component = { id: string; version: string; sourceCommit: string; artifacts: { target: string; sha256: string; version?: string; sourceCommit?: string }[] };
type Track = { id: string; digest: string; releaseId: string; generation: number; components: Component[]; targets: string[]; featureFlags: Record<string, boolean> };
type Promotion = { id: string; source: string; destination: string; state: string; reason?: string; updatedAt?: string; at?: string };
type Overview = { available: boolean; policy?: string; observedAt?: string; tracks: Track[]; candidates: Promotion[]; history: Promotion[]; installed?: { track: string; releaseId: string; manifestDigest: string } | null };
const order = ['developer-preview', 'early-release', 'general-release'];
const names: Record<string, string> = { 'developer-preview': 'Developer preview', 'early-release': 'Early release', 'general-release': 'General release' };
const label = (value: string) => names[value] ?? value.replaceAll('_', ' ').replaceAll('-', ' ');
const changed = (current: Component, other?: Component) => !other || current.version !== other.version || current.sourceCommit !== other.sourceCommit || JSON.stringify(current.artifacts) !== JSON.stringify(other.artifacts);
export function SystemReleaseTracks({ selected, onSelect, active: visible = true }: { selected: string | null; onSelect: (track: string) => void; active?: boolean }) {
 const { session } = useAuth();
 const userId = session.user.id;
 const queryClient = useQueryClient();
 const tracksKey = useMemo(() => systemReleasesKey(userId), [userId]);
 const [error, setError] = useState('');
 const [artifactComponent, setArtifactComponent] = useState<string | null>(null);
 useEffect(() => { setArtifactComponent(null); }, [selected]);
 const alive = useRef(true);
 const startedRead = useRef(false);
 useEffect(() => {
  alive.current = true;
  return () => { alive.current = false; };
 }, []);
 const tracksQuery = useQuery<Overview | null>({
  queryKey: tracksKey,
  enabled: visible,
  staleTime: 60_000,
  retry: false,
  refetchOnWindowFocus: 'always',
  refetchInterval: visible ? () => (typeof document !== 'undefined' && document.hidden ? false : 10_000) : false,
  queryFn: async ({ signal }) => {
   const started = startedRead.current;
   startedRead.current = false;
   try {
    const value = await request<Overview>('/api/v1/system/releases', { signal });
    if (!alive.current || signal.aborted) return value;
    setError('');
    return value;
   } catch (failure) {
    if (!signal.aborted && alive.current) {
     const shown = queryClient.getQueryData(tracksKey) != null;
     const outcome = failedReadOutcome(failure, { shown, started });
     if (outcome === 'refused') {
      queryClient.setQueryData(tracksKey, null);
      setError(userMessage(failure));
     } else if (outcome === 'in-place') {
      setError(userMessage(failure));
     }
    }
    throw failure;
   }
  },
 });
 const data = tracksQuery.data ?? null;
 const busy = tracksQuery.isFetching;
 const retryLoad = () => {
  startedRead.current = true;
  void tracksQuery.refetch();
 };
 useEffect(() => {
  if (!visible) return;
  const onVisibility = () => {
   if (!document.hidden) void tracksQuery.refetch();
  };
  document.addEventListener('visibilitychange', onVisibility);
  return () => document.removeEventListener('visibilitychange', onVisibility);
 }, [visible, tracksQuery.refetch]);
 const tracks=useMemo(()=>order.flatMap(id=>data?.tracks?.filter(track=>track.id===id)??[]),[data]);
 const active=tracks.find(track=>track.id===selected)??tracks[0];
 const previous=tracks.find(track=>track.id===order[order.indexOf(active?.id??'')+1]);
 const removed=previous?.components.filter(component=>!active?.components.some(current=>current.id===component.id))??[];
 return <div className="grid min-w-0 gap-6 [&>*]:min-w-0" aria-busy={busy}>
  {data?.policy==='automatic'&&<p className="m-0 text-sm text-muted-foreground">Automatic promotion</p>}
  {error&&<ReleaseNotice action={<Button variant="outline" size="sm" disabled={busy} onClick={retryLoad}>Try again</Button>}>{error}</ReleaseNotice>}
  {!data&&!error&&<LoadingPulse label="Loading tracks…" />}
  {data&&!data.available&&<EmptyList message="System tracks aren’t connected to this installation."/>}
  {data?.available&&<>
   <div className="grid gap-3 md:grid-cols-3">{tracks.map((track,index)=>{const next=tracks[index+1];const diff=next?track.components.filter(item=>changed(item,next.components.find(other=>other.id===item.id))):[];const removedCount=next?.components.filter(item=>!track.components.some(current=>current.id===item.id)).length??0;const differenceCount=diff.length+removedCount;return <Button key={track.id} variant="outline" aria-pressed={active?.id===track.id} onClick={()=>onSelect(track.id)}
    className="grid h-auto w-full content-start justify-stretch gap-1.5 rounded-lg p-4 text-left font-normal whitespace-normal aria-pressed:border-stroke-strong aria-pressed:bg-secondary">
    <span className="flex min-h-5 items-center justify-between gap-2 text-sm text-muted-foreground"><span>{label(track.id)}</span>{data.installed?.manifestDigest===track.digest&&<StatusPill tone="done">Installed</StatusPill>}</span>
    <span className="text-base font-semibold wrap-anywhere">{track.releaseId||track.digest.slice(0,12)}</span>
    {next&&<span className="text-xs text-muted-foreground">{differenceCount===0?`Matches ${label(next.id)}`:`${differenceCount} ${differenceCount===1?'change':'changes'} from ${label(next.id)}`}</span>}
   </Button>})}</div>
   {data.installed&&!tracks.some(track=>track.digest===data.installed?.manifestDigest)&&<p className="m-0 text-sm text-muted-foreground">Installed: {label(data.installed.track)} · {data.installed.releaseId||data.installed.manifestDigest.slice(0,12)}</p>}
   {!!data.candidates?.length&&<section aria-label="Promotion progress" className="grid gap-1"><SectionTitle as="h2">Promotion progress</SectionTitle><DividedList>{data.candidates.map(item=><DetailRow key={item.id} icon={<ArrowRight size={16}/>} title={`${label(item.source)} → ${label(item.destination)}`} meta={<span>{label(item.state)}{item.reason?` · ${item.reason}`:''}</span>}/>)}</DividedList></section>}
   {active&&<section aria-label={`${label(active.id)} contents`} className="grid gap-3 [&>*]:min-w-0"><SectionTitle as="h2">{label(active.id)}</SectionTitle>
    {artifactComponent ? <section aria-label="Component artifacts" className="grid min-w-0 gap-3 [&>*]:min-w-0">
      <DetailHeader actions={<Button variant="ghost" size="icon-sm" aria-label="Close artifacts" onClick={()=>setArtifactComponent(null)}><X/></Button>}><SectionTitle>{artifactComponent} artifacts</SectionTitle></DetailHeader>
      <Table aria-label="Artifact digests" surface="plain" responsive="stacked"><TableHeader><TableRow><TableHead>Target</TableHead><TableHead>Version</TableHead><TableHead>Source</TableHead><TableHead>Digest</TableHead></TableRow></TableHeader><TableBody>{active.components.find(component=>component.id===artifactComponent)?.artifacts.map(artifact=><TableRow key={artifact.target}><TableCell className="wrap-anywhere">{artifact.target}</TableCell><TableCell className="wrap-anywhere">{artifact.version||'—'}</TableCell><TableCell>{artifact.sourceCommit?<CommitId sha={artifact.sourceCommit} length={12}/>:'—'}</TableCell><TableCell><code className="font-mono text-xs break-all text-muted-foreground">{artifact.sha256}</code></TableCell></TableRow>)}</TableBody></Table>
    </section> : <Table aria-label="Track components" surface="plain" responsive="stacked"><TableHeader><TableRow><TableHead>Component</TableHead><TableHead>Version</TableHead><TableHead>Source</TableHead>{previous&&<TableHead>Since {label(previous.id)}</TableHead>}<TableHead>Artifacts</TableHead></TableRow></TableHeader><TableBody>{active.components.map(component=><TableRow key={component.id}>
      <TableCell className="font-medium wrap-anywhere">{component.id}</TableCell><TableCell><code className="font-mono text-xs" title={component.version}>{component.version.length>24?component.version.slice(0,12):component.version}</code></TableCell><TableCell>{component.sourceCommit?<CommitId sha={component.sourceCommit} length={12}/>:'—'}</TableCell>
      {previous&&<TableCell><span className="inline-flex items-center gap-1.5 whitespace-nowrap">{changed(component,previous.components.find(other=>other.id===component.id))?<><Circle size={12} className="text-info" aria-hidden="true"/>Changed</>:<><Check size={12} className="text-muted-foreground" aria-hidden="true"/>Unchanged</>}</span></TableCell>}
      <TableCell><Button variant="ghost" size="sm" className="-ml-2.5" aria-label={`View ${component.id} artifacts`} onClick={()=>setArtifactComponent(component.id)}>{component.artifacts.length} {component.artifacts.length===1?'target':'targets'}</Button></TableCell>
    </TableRow>)}{removed.map(component=><TableRow key={`removed:${component.id}`}><TableCell className="wrap-anywhere">{component.id}</TableCell><TableCell>—</TableCell><TableCell>—</TableCell><TableCell>Removed since {label(previous!.id)}</TableCell><TableCell>—</TableCell></TableRow>)}</TableBody></Table>}
    <EvidenceDisclosure key={active.id} label="Track details"><dl><dt>Generation</dt><dd>{active.generation}</dd><dt>Manifest</dt><dd><code className="font-mono text-xs break-all">{active.digest}</code></dd><dt>Targets</dt><dd>{active.targets.join(', ')}</dd></dl>
    {Object.keys(active.featureFlags??{}).length>0&&<section aria-label="Feature defaults" className="grid gap-2"><h3 className="text-sm font-medium">Feature defaults</h3><DividedList>{Object.entries(active.featureFlags).map(([name,enabled])=><DetailRow key={name} icon={enabled?<Check size={14}/>:<Circle size={14}/>} title={name} meta={enabled?'Enabled':'Disabled'}/>)}</DividedList></section>}
    </EvidenceDisclosure>
   </section>}
   {!!data.history?.length&&<EvidenceDisclosure label="Promotion history"><DividedList>{data.history.map((item,index)=><DetailRow key={`${item.id}:${index}`} icon={<Check size={16}/>} title={`${label(item.source)} → ${label(item.destination)}`} meta={<span>{label(item.state)}{item.at?` · ${dateAndTime(item.at)}`:''}{item.reason?` · ${item.reason}`:''}</span>}/>)}</DividedList></EvidenceDisclosure>}
  </>}
 </div>;
}
