import { useLocalDraft } from "./components/useLocalDraft";
import { useState } from "react";
import { CircleCheck, Check, Clock, AlertCircle, MessageCircle, Activity } from "lucide-react";
import { Button } from "@/components/ui/button";
import { DividedList } from "./components/DividedList";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { PanelAddAction } from "./components/PanelAddAction";
import { ChatComposer } from "./components/ChatComposer";
import { DetailRow } from "./components/DetailRow";
import { EvidenceDisclosure } from "./components/EvidenceDisclosure";
import { PillPicker } from "./components/PillPicker";
import { StatusPill } from "./components/StatusPill";
import { lifecycleFor, updateLifecycle } from "./lifecycle.mjs";
import { currentUserId } from "./approval-identity.mjs";
import "./lifecycle-panel.css";

type Thread = Parameters<typeof lifecycleFor>[0];
type Action = Parameters<typeof updateLifecycle>[1];
type Apply = (action: Action) => boolean;
type Props = { thread: Thread; update?: (thread: Thread) => void; context?: "prototype" | "release"; versionId?: string };
export const releaseStateLabels: Record<string, string> = {
  "awaiting-approval": "Awaiting approval", held: "Held", ready: "Ready to release", deploying: "Deploying", verifying: "Verifying", verified: "Verified", "recovery-required": "Recovery required",
};

export function CheckEvidenceRow({ label, status, evidence }: { label: string; status: string; evidence?: string }) {
  const Icon = ["passed", "ready", "resolved", "verified"].includes(status) ? CircleCheck : ["failed", "recovery-required"].includes(status) ? AlertCircle : Clock;
  return <DetailRow icon={<Icon size={16} />} title={<>{label}<span className="sr-only">: {status.replaceAll("-", " ")}</span></>}>
    {evidence && <p>{evidence}</p>}
  </DetailRow>;
}

export function LifecyclePanel({ thread, update, context = "prototype", versionId }: Props) {
  const lifecycle = lifecycleFor(thread);
  const selected = versionId || lifecycle.currentVersionId;
  const [error, setError] = useState("");
  const questions = lifecycle.questions.filter((q: any) => q.versionId === selected);
  const findings = lifecycle.findings.filter((f: any) => f.versionId === selected);
  function apply(action: Action) {
    if (!update) return false;
    try { update(updateLifecycle(thread, action)); setError(""); return true; }
    catch (e) { setError((e as Error).message); return false; }
  }
  return <div className="lifecycle-panel">
    {context === "release" && <section aria-label="Release progress" className="lifecycle-section">
      <PanelContentHeader title={releaseStateLabels[lifecycle.release.status]} actions={<PillPicker value={lifecycle.release.policy} ariaLabel="Release policy" disabled={!update} onChange={policy => apply({type:"release/policy",policy})} options={[{value:"auto",label:"Automatic"},{value:"hold",label:"Hold"},{value:"manual",label:"Release manually"}]} />}/>
      {lifecycle.release.status === "ready" && <Button size="sm" disabled={!update} onClick={() => apply({type:"release/start"})}>Release</Button>}
      {lifecycle.release.status === "recovery-required" && <DividedList><DetailRow icon={<AlertCircle size={16}/>} title={lifecycle.release.evidence || "Smoke checks failed."} actions={<Button size="sm" variant="secondary" disabled={!update || lifecycle.release.policy === "hold"} onClick={() => apply({type:"release/start"})}>Retry release</Button>}/></DividedList>}
      {lifecycle.release.status === "verified" && lifecycle.release.evidence && <StatusPill><Check size={14} aria-hidden="true"/>Smoke checks passed</StatusPill>}
    </section>}
    {questions.length > 0 && <section className="lifecycle-section" aria-label="Delivery questions"><PanelContentHeader title="Questions"/><DividedList>{questions.map((q: any) => <Question key={q.id} threadId={thread.id} question={q} members={thread.members} apply={apply} enabled={!!update}/>)}</DividedList></section>}
    {findings.length > 0 && <section className="lifecycle-section" aria-label="Lifecycle signals"><PanelContentHeader title="Signals"/><DividedList>{findings.map((finding: any) => <Finding key={finding.id} threadId={thread.id} finding={finding} apply={apply} enabled={!!update}/>)}</DividedList></section>}
    {error && <p role="alert">{error}</p>}
  </div>;
}
function Question({threadId,question:q,members,apply,enabled}:{threadId:string;question:any;members:any[];apply:Apply;enabled:boolean}) {
  const [answer,setAnswer,clearAnswer]=useLocalDraft([threadId,"question",q.versionId,q.id,currentUserId,"answer"]);
  const assignee = members.find(m=>m.id===q.assigneeId)?.name || q.assigneeId;
  return <DetailRow icon={<MessageCircle size={16}/>} title={q.text} meta={q.status === "answered" ? `Answered by ${assignee}` : undefined} actions={q.status !== "answered" && <PillPicker value={q.assigneeId} ariaLabel="Assign question" disabled={!enabled} onChange={assigneeId=>apply({type:"question/reassign",id:q.id,assigneeId})} options={members.map(m=>({value:m.id,label:m.name}))}/>}>
    {q.evidence && <EvidenceDisclosure label="Context"><p>{q.evidence}</p></EvidenceDisclosure>}
    {q.status === "answered" ? <p>{q.answer}</p> : q.assigneeId === currentUserId && enabled && <ChatComposer label="Answer" value={answer} submitLabel="Answer" textareaProps={{placeholder:"Your answer…",onChange:e=>setAnswer(e.target.value)}} onSubmit={()=>{if(apply({type:"question/answer",id:q.id,actorId:currentUserId,answer})) clearAnswer();}}/>}
  </DetailRow>;
}
function Finding({threadId,finding:f,apply,enabled}:{threadId:string;finding:any;apply:Apply;enabled:boolean}) {
  const [editing,setEditing]=useState(false);
  const [resolution,setResolution,clearResolution]=useLocalDraft([threadId,"finding",f.versionId,f.id,"resolution"]);
  return <DetailRow icon={<Activity size={16}/>} title={f.title} meta={`${f.stage} · ${f.status}${f.remediationVersionId ? ` · Fix in ${f.remediationVersionId}` : ""}`} actions={<>
    {f.status !== "resolved" && f.scope === "agreed" && !f.remediationVersionId && enabled && <Button size="sm" variant="secondary" onClick={()=>apply({type:"finding/fix",id:f.id})}>Fix in scope</Button>}
    {f.status !== "resolved" && enabled && <PanelAddAction label="Record resolution" open={editing} onToggle={()=>setEditing(!editing)}/>}
  </>}>
    <EvidenceDisclosure><p>{f.evidence}</p>{f.resolution && <p>{f.resolution}</p>}</EvidenceDisclosure>
    {editing && <ChatComposer label="Resolution evidence" value={resolution} submitLabel="Save resolution" textareaProps={{placeholder:"What changed and how was it checked?",onChange:e=>setResolution(e.target.value)}} onSubmit={()=>{if(apply({type:"finding/resolve",id:f.id,resolution})){setEditing(false);clearResolution();}}}/>}
  </DetailRow>;
}

export function LifecycleQuestions({thread,update}: {thread:Thread;update:(thread:Thread)=>void}) {
 const [error,setError]=useState("");
 const questions=lifecycleFor(thread).questions.filter((q:any)=>q.status === "open");
 if (!questions.length) return null;
 function apply(action:Action) { try {update(updateLifecycle(thread,action));setError("");return true;} catch(e) {setError((e as Error).message);return false;} }
 return <section className="lifecycle-panel" aria-label="Delivery questions"><DividedList>{questions.map((q:any)=><Question key={q.id} threadId={thread.id} question={q} members={thread.members} apply={apply} enabled/>)}</DividedList>{error && <p role="alert">{error}</p>}</section>;
}
