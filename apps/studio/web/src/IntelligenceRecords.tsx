import { IntelligenceInbox } from "./IntelligenceInbox";
import { useEffect,useState } from "react";
import { Clock,FileText,Target } from "lucide-react";
import { Button } from "./components/ui/button";
import { PageContent } from "./components/PageContent";
import { PageHeader } from "./components/PageHeader";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { DetailRow } from "./components/DetailRow";
import { DividedList } from "./components/DividedList";
import { EmptyList } from "./components/EmptyList";
import { EvidenceDisclosure } from "./components/EvidenceDisclosure";
import { intelligenceOperation,useIntelligence,type IntelligenceRecord } from "./agent-intelligence";
export function IntelligenceRecordView({orgId,record,onBack,onOpen}:{orgId:string;record:IntelligenceRecord;onBack:()=>void;onOpen:(id:string)=>void}) {
  const [current,setCurrent]=useState(record);const [error,setError]=useState("");
  useEffect(()=>{let disposed=false;setCurrent(record);setError("");void intelligenceOperation(orgId,record.id,"goals.get",{id:record.id}).then(value=>{if(!disposed)setCurrent(value);},cause=>{if(!disposed)setError((cause as Error).message);});return()=>{disposed=true;};},[orgId,record.id,record.version]);
  const data=current.data||{};
  return <PageContent aria-label={current.title}>
    <PageHeader title={current.title} actions={<Button variant="ghost" size="sm" onClick={onBack}>Back to threads</Button>}/>
    {error?<p role="alert">{error}</p>:<>
      {data.state&&<p>{data.state}</p>}
      {current.parentId&&<Button variant="ghost" size="sm" onClick={()=>onOpen(current.parentId!)}>Open parent</Button>}
      {current.body&&<p className="whitespace-pre-wrap">{current.body}</p>}
      {current.kind==="measure"&&<p>{data.measureValue??"—"}{data.measureTarget!=null?` / ${data.measureTarget}`:""} {data.unit}</p>}
      {!!current.evidence?.length&&<EvidenceDisclosure><DividedList>{current.evidence.map(item=><DetailRow key={item.id} icon={<FileText size={16}/>} title={item.body} meta={`v${item.sourceVersion}${item.stale?" · Source changed":""}`} actions={<Button variant="ghost" size="sm" onClick={()=>onOpen(item.sourceId)}>Open source</Button>}/>)}</DividedList></EvidenceDisclosure>}
    </>}
  </PageContent>;
}
export function IntelligenceRoutines({orgId}:{orgId:string}) {
  const intelligence=useIntelligence(orgId);const [busy,setBusy]=useState<string|null>(null);const [error,setError]=useState("");
  async function pause(id:string,target:string,paused:boolean){setBusy(id);setError("");try{await intelligenceOperation(orgId,target,"routine.pause",{id,paused});intelligence.refresh();}catch(cause){setError((cause as Error).message);}finally{setBusy(null);}}
  return <><PanelContentHeader title="Routines"/>{error&&<p role="alert" className="text-sm text-destructive">{error}</p>}
    <IntelligenceInbox orgId={orgId} automation={intelligence.automation} onReplied={intelligence.refresh}/>
    <DividedList card>{intelligence.routines.map(routine=><DetailRow key={routine.id} icon={<Clock size={17}/>} title={routine.targetTitle||"Routine"} meta={routine.trigger?.kind==="signals.finding.created.v1"?"New findings":[routine.localTime,routine.timezone].filter(Boolean).join(" · ")||"Not scheduled"} actions={<Button variant="outline" size="sm" disabled={busy===routine.id} aria-label={`${routine.paused?"Resume":"Pause"} ${routine.targetTitle||"routine"}`} onClick={()=>void pause(routine.id,routine.targetId,!routine.paused)}>{routine.paused?"Resume":"Pause"}</Button>}>{routine.paused?<p className="text-sm text-muted-foreground">Paused</p>:routine.nextDueAt&&<p className="text-sm text-muted-foreground">Next {new Date(routine.nextDueAt).toLocaleString()}</p>}</DetailRow>)}</DividedList>
    {intelligence.error?<EmptyList role="alert" message={intelligence.error}/>:intelligence.loaded&&!intelligence.routines.length&&<EmptyList message="No routines."/>}
  </>;
}
export const intelligenceRecordIcon=(kind:string)=>kind==="goal"?<Target size={20}/>:<FileText size={20}/>;
