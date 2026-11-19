import { useEffect,useState } from "react";
import { FileText,Target } from "lucide-react";
import { Button } from "./components/ui/button";
import { PageContent } from "./components/PageContent";
import { PageHeader } from "./components/PageHeader";
import { DetailRow } from "./components/DetailRow";
import { DividedList } from "./components/DividedList";
import { EvidenceDisclosure } from "./components/EvidenceDisclosure";
import { intelligenceOperation,type IntelligenceRecord } from "./agent-intelligence";
import { userMessage } from "./api-errors.mjs";
export function IntelligenceRecordView({orgId,record,onBack,onOpen}:{orgId:string;record:IntelligenceRecord;onBack:()=>void;onOpen:(id:string)=>void}) {
  const [current,setCurrent]=useState(record);const [error,setError]=useState("");
  useEffect(()=>{let disposed=false;setCurrent(record);setError("");void intelligenceOperation(orgId,record.id,"goals.get",{id:record.id}).then(value=>{if(!disposed)setCurrent(value);},cause=>{if(!disposed)setError(userMessage(cause));});return()=>{disposed=true;};},[orgId,record.id,record.version]);
  const data=current.data||{};
  return <PageContent aria-label={current.title}>
    <PageHeader title={current.title} actions={<Button variant="ghost" size="sm" onClick={onBack}>Back to threads</Button>}/>
    {error?<p role="alert">{error}</p>:<>
      {data.state&&<p>{data.state}</p>}
      {current.parentId&&<Button variant="ghost" size="sm" onClick={()=>onOpen(current.parentId!)}>Open parent</Button>}
      {current.body&&<p className="whitespace-pre-wrap break-words">{current.body}</p>}
      {current.kind==="measure"&&<p>{data.measureValue??"—"}{data.measureTarget!=null?` / ${data.measureTarget}`:""} {data.unit}</p>}
      {!!current.evidence?.length&&<EvidenceDisclosure><DividedList>{current.evidence.map(item=><DetailRow key={item.id} icon={<FileText size={16}/>} title={item.body} meta={`v${item.sourceVersion}${item.stale?" · Source changed":""}`} actions={<Button variant="ghost" size="sm" onClick={()=>onOpen(item.sourceId)}>Open source</Button>}/>)}</DividedList></EvidenceDisclosure>}
    </>}
  </PageContent>;
}
export const intelligenceRecordIcon=(kind:string)=>kind==="goal"?<Target size={20}/>:<FileText size={20}/>;
