import { useEffect, useMemo, useRef, useState } from 'react';
import { ArrowRight, Check, Circle, X } from 'lucide-react';
import { request } from './api';
import { Button } from './components/ui/button';
import { Badge } from './components/ui/badge';
import { EmptyList } from './components/EmptyList';
import { DetailRow } from './components/DetailRow';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from './components/ui/table';
import { DividedList } from './components/DividedList';
import { LoadingPulse } from './components/LoadingPulse';
import { EvidenceDisclosure } from './components/EvidenceDisclosure';
import { failedReadOutcome, userMessage } from "./api-errors.mjs";
import { toast } from './components/ui/sonner';
type Component = { id: string; version: string; sourceCommit: string; artifacts: { target: string; sha256: string; version?: string; sourceCommit?: string }[] };
type Track = { id: string; digest: string; releaseId: string; generation: number; components: Component[]; targets: string[]; featureFlags: Record<string, boolean> };
type Promotion = { id: string; source: string; destination: string; state: string; reason?: string; updatedAt?: string; at?: string };
type Overview = { available: boolean; policy?: string; observedAt?: string; tracks: Track[]; candidates: Promotion[]; history: Promotion[]; installed?: { track: string; releaseId: string; manifestDigest: string } | null };
const order = ['developer-preview', 'early-release', 'general-release'];
const names: Record<string, string> = { 'developer-preview': 'Developer preview', 'early-release': 'Early release', 'general-release': 'General release' };
const label = (value: string) => names[value] ?? value.replaceAll('_', ' ').replaceAll('-', ' ');
const changed = (current: Component, other?: Component) => !other || current.version !== other.version || current.sourceCommit !== other.sourceCommit || JSON.stringify(current.artifacts) !== JSON.stringify(other.artifacts);
export function SystemReleaseTracks({ selected, onSelect, active: visible = true }: { selected: string | null; onSelect: (track: string) => void; active?: boolean }) {
 const [data,setData]=useState<Overview|null>(null), [error,setError]=useState(''), [busy,setBusy]=useState(false);
 const [artifactComponent, setArtifactComponent] = useState<string | null>(null);
 useEffect(() => { setArtifactComponent(null); }, [selected]);
 const pending=useRef(false), generation=useRef(0), refreshedAt=useRef(0);
 // The polling closure keeps an old render's state; failures check what is on screen now.
 const shown=useRef(data); shown.current=data;
 async function refresh(started:boolean,signal?:AbortSignal) {
  if(pending.current)return;pending.current=true;setBusy(true);const current=++generation.current;
  try {const value=await request<Overview>('/api/v1/system/releases',{signal});if(current===generation.current&&!signal?.aborted){setData(value);setError('');refreshedAt.current=Date.now()}}
  catch(failure){if(current===generation.current&&!signal?.aborted){const outcome=failedReadOutcome(failure,{shown:!!shown.current,started});if(outcome==='refused'){setData(null);setError(userMessage(failure))}else if(outcome==='in-place')setError(userMessage(failure));else if(outcome==='toast')toast.error(userMessage(failure),{id:'tracks:load'})}}
  finally{if(current===generation.current){pending.current=false;setBusy(false)}}
 }
 useEffect(() => {
  if (!visible) { setBusy(false); return; }
  const controller = new AbortController();
  const poll = () => { if (!document.hidden) void refresh(false, controller.signal); };
  if (Date.now() - refreshedAt.current >= 10000) poll();
  const timer = window.setInterval(poll, 10000);
  document.addEventListener('visibilitychange', poll);
  return () => {
   generation.current++;
   pending.current = false;
   controller.abort();
   clearInterval(timer);
   document.removeEventListener('visibilitychange', poll);
  };
 }, [visible]);
 const tracks=useMemo(()=>order.flatMap(id=>data?.tracks?.filter(track=>track.id===id)??[]),[data]);
 const active=tracks.find(track=>track.id===selected)??tracks[0];
 const previous=tracks.find(track=>track.id===order[order.indexOf(active?.id??'')+1]);
 const removed=previous?.components.filter(component=>!active?.components.some(current=>current.id===component.id))??[];
 return <div className="release-workspace" aria-busy={busy}>
  {data?.policy==='automatic'&&<p className="text-sm text-muted-foreground">Automatic promotion</p>}
  {error&&<div role="alert" className="release-notice"><span>{error}</span><Button variant="outline" size="sm" disabled={busy} onClick={()=>void refresh(true)}>Try again</Button></div>}
  {!data&&!error&&<LoadingPulse label="Loading tracks…" />}
  {data&&!data.available&&<EmptyList message="System tracks aren’t connected to this installation."/>}
  {data?.available&&<>
   <div className="release-track-grid">{tracks.map((track,index)=>{const next=tracks[index+1];const diff=next?track.components.filter(item=>changed(item,next.components.find(other=>other.id===item.id))):[];const removedCount=next?.components.filter(item=>!track.components.some(current=>current.id===item.id)).length??0;const differenceCount=diff.length+removedCount;return <Button key={track.id} variant="outline" className="release-track-card" aria-pressed={active?.id===track.id} onClick={()=>onSelect(track.id)}>
    <span className="release-track-name"><span>{label(track.id)}</span>{data.installed?.manifestDigest===track.digest&&<Badge variant="secondary">Installed</Badge>}</span>
    <span className="release-track-release">{track.releaseId||track.digest.slice(0,12)}</span>
    {next&&<span className="text-xs text-muted-foreground font-normal">{differenceCount===0?`Matches ${label(next.id)}`:`${differenceCount} ${differenceCount===1?'change':'changes'} from ${label(next.id)}`}</span>}
   </Button>})}</div>
   {data.installed&&!tracks.some(track=>track.digest===data.installed?.manifestDigest)&&<p className="text-sm text-muted-foreground">Installed: {label(data.installed.track)} · {data.installed.releaseId||data.installed.manifestDigest.slice(0,12)}</p>}
   {!!data.candidates?.length&&<section aria-label="Promotion progress" className="grid gap-2"><h2 className="text-sm font-medium">Promotion progress</h2><DividedList>{data.candidates.map(item=><DetailRow key={item.id} icon={<ArrowRight size={16}/>} title={`${label(item.source)} → ${label(item.destination)}`} meta={<span>{label(item.state)}{item.reason?` · ${item.reason}`:''}</span>}/>)}</DividedList></section>}
   {active&&<section aria-label={`${label(active.id)} contents`} className="grid gap-3"><div className="flex flex-wrap justify-between gap-2"><h2 className="text-sm font-medium">{label(active.id)}</h2></div>
    {artifactComponent ? <section aria-label="Component artifacts" className="grid gap-3">
      <header className="release-detail-header"><h3 className="text-sm font-medium">{artifactComponent} artifacts</h3><Button variant="ghost" size="icon-sm" aria-label="Close artifacts" onClick={()=>setArtifactComponent(null)}><X size={16}/></Button></header>
      <Table aria-label="Artifact digests" surface="plain"><TableHeader><TableRow><TableHead>Target</TableHead><TableHead>Version</TableHead><TableHead>Source</TableHead><TableHead>Digest</TableHead></TableRow></TableHeader><TableBody>{active.components.find(component=>component.id===artifactComponent)?.artifacts.map(artifact=><TableRow key={artifact.target}><TableCell>{artifact.target}</TableCell><TableCell>{artifact.version||'—'}</TableCell><TableCell><code title={artifact.sourceCommit}>{artifact.sourceCommit?.slice(0,12)||'—'}</code></TableCell><TableCell><code className="break-all">{artifact.sha256}</code></TableCell></TableRow>)}</TableBody></Table>
    </section> : <Table aria-label="Track components" surface="plain"><TableHeader><TableRow><TableHead>Component</TableHead><TableHead>Version</TableHead><TableHead>Source</TableHead>{previous&&<TableHead>Since {label(previous.id)}</TableHead>}<TableHead>Artifacts</TableHead></TableRow></TableHeader><TableBody>{active.components.map(component=><TableRow key={component.id}>
      <TableCell>{component.id}</TableCell><TableCell><code title={component.version}>{component.version.length>24?component.version.slice(0,12):component.version}</code></TableCell><TableCell><code title={component.sourceCommit}>{component.sourceCommit?.slice(0,12)||'—'}</code></TableCell>
      {previous&&<TableCell><span className="release-stage">{changed(component,previous.components.find(other=>other.id===component.id))?<><Circle size={12}/>Changed</>:<><Check size={12}/>Unchanged</>}</span></TableCell>}
      <TableCell><Button variant="ghost" size="sm" aria-label={`View ${component.id} artifacts`} onClick={()=>setArtifactComponent(component.id)}>{component.artifacts.length} {component.artifacts.length===1?'target':'targets'}</Button></TableCell>
    </TableRow>)}{removed.map(component=><TableRow key={`removed:${component.id}`}><TableCell>{component.id}</TableCell><TableCell>—</TableCell><TableCell>—</TableCell><TableCell>Removed since {label(previous!.id)}</TableCell><TableCell>—</TableCell></TableRow>)}</TableBody></Table>}
    <EvidenceDisclosure key={active.id} label="Track details"><dl><dt>Generation</dt><dd>{active.generation}</dd><dt>Manifest</dt><dd><code className="break-all">{active.digest}</code></dd><dt>Targets</dt><dd>{active.targets.join(', ')}</dd></dl>
    {Object.keys(active.featureFlags??{}).length>0&&<section aria-label="Feature defaults" className="grid gap-2"><h3 className="text-sm font-medium">Feature defaults</h3><DividedList>{Object.entries(active.featureFlags).map(([name,enabled])=><DetailRow key={name} icon={enabled?<Check size={14}/>:<Circle size={14}/>} title={name} meta={enabled?'Enabled':'Disabled'}/>)}</DividedList></section>}
    </EvidenceDisclosure>
   </section>}
   {!!data.history?.length&&<EvidenceDisclosure label="Promotion history"><DividedList>{data.history.map((item,index)=><DetailRow key={`${item.id}:${index}`} icon={<Check size={16}/>} title={`${label(item.source)} → ${label(item.destination)}`} meta={<span>{label(item.state)}{item.at?` · ${new Date(item.at).toLocaleString()}`:''}{item.reason?` · ${item.reason}`:''}</span>}/>)}</DividedList></EvidenceDisclosure>}
  </>}
 </div>;
}
