import { useLocalDraft } from "./components/useLocalDraft";
import { useState } from "react";
import { CircleCheck, Check, Clock, AlertCircle, MessageCircleQuestion, Activity } from "lucide-react";
import { Button } from "@/components/ui/button";
import { DividedList } from "./components/DividedList";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { PanelAddAction } from "./components/PanelAddAction";
import { ChatComposer } from "./components/ChatComposer";
import { DetailRow } from "./components/DetailRow";
import { EvidenceDisclosure } from "./components/EvidenceDisclosure";
import { memberName } from "./member-name.mjs";
import { PillPicker } from "./components/PillPicker";
import { StatusPill } from "./components/StatusPill";
import { lifecycleFor, updateLifecycle } from "./lifecycle.mjs";
import type { ThreadCommand } from "./api";
import type { ThreadDetail } from "./thread-shapes";
import "./lifecycle-panel.css";
import { runAction } from "./run-action";

type Action = Parameters<typeof updateLifecycle>[1];
/** `onFormError` takes a typed composer's rejection to that composer's slot. Without it the action is a button or picker. */
type Apply = (action: Action, onFormError?: (message: string) => void) => Promise<boolean>;
/** Runs one lifecycle action. A button or picker toasts its failure under its id, and its uncertain
 * outcome stays on the panel foot (`setFootError`) until the next action or success. */
async function runLifecycleAction(action: Action, work: () => Promise<unknown>, setFootError: (message: string) => void, onFormError?: (message: string) => void) {
  if (onFormError) return await runAction(async () => { await work(); setFootError(""); }, { onFormError }) === "ok";
  setFootError("");
  return await runAction(work, { toastId: action.type === "question/reassign" ? "lifecycle:question" : "lifecycle:command", onUncertain: setFootError }) === "ok";
}
type Props = { thread: ThreadDetail; command?: ThreadCommand; currentUserId: string; context?: "prototype" | "release"; versionId?: string };
export const releaseStateLabels: Record<string, string> = {
  "awaiting-approval": "Awaiting approval", held: "Held", ready: "Ready to release", deploying: "Deploying", verifying: "Verifying", verified: "Verified", "recovery-required": "Recovery required",
};

export function CheckEvidenceRow({ label, status, evidence }: { label: string; status: string; evidence?: string }) {
  const Icon = ["passed", "ready", "resolved", "verified"].includes(status) ? CircleCheck : ["failed", "recovery-required"].includes(status) ? AlertCircle : Clock;
  return <DetailRow icon={<Icon size={16} />} title={<>{label}<span className="sr-only">: {status.replaceAll("-", " ")}</span></>}>
    {evidence && <p>{evidence}</p>}
  </DetailRow>;
}

export function LifecyclePanel({ thread, command, currentUserId, context = "prototype", versionId }: Props) {
  const lifecycle = lifecycleFor(thread);
  const selected = versionId || lifecycle.currentVersionId;
  const currentSelection=selected===lifecycle.currentVersionId;
  const currentVersion=lifecycle.versions.find((version:any)=>version.id===lifecycle.currentVersionId);
  const [error, setError] = useState("");
  const questions = lifecycle.questions.filter((q: any) => q.versionId === selected);
  const findings = lifecycle.findings.filter((f: any) => f.versionId === selected);
  async function apply(action: Action, onFormError?: (message: string) => void) {
    if(!command)return false;
    return runLifecycleAction(action, async () => {const [name,payload]=lifecycleCommand(action);
      if(name === "release" && !currentSelection)throw new Error("Select the current preview to release.");
      const finding=name === "feedback" ? lifecycle.findings.find((item:any)=>item.id===(action as any).id) : undefined;
      const boundPayload=name === "release" ? {...payload,acceptanceOperationId:thread.acceptanceOperationId} : name === "feedback" ? {...payload,commit:currentVersion?.commit,text:[finding?.title,finding?.evidence].filter(Boolean).join("\n\n")} : payload;
      await command(name,boundPayload);}, setError, onFormError);
  }
  return <div className="lifecycle-panel">
    {context === "release" && <section aria-label="Release progress" className="lifecycle-section">
      <PanelContentHeader title={releaseStateLabels[lifecycle.release.status]} actions={<PillPicker value={lifecycle.release.policy} ariaLabel="Release policy" disabled={!command} onChange={policy => apply({type:"release/policy",policy})} options={[{value:"auto",label:"Automatic"},{value:"hold",label:"Hold"},{value:"manual",label:"Release manually"}]} />}/>
      {lifecycle.release.status === "ready" && <Button size="sm" disabled={!command || !currentSelection} onClick={() => apply({type:"release/start"})}>Release</Button>}
      {lifecycle.release.status === "recovery-required" && <DividedList><DetailRow icon={<AlertCircle size={16} aria-hidden="true" />} title={lifecycle.release.evidence || "Smoke checks failed."} actions={<Button size="sm" variant="secondary" disabled={!command || !currentSelection || lifecycle.release.policy === "hold"} onClick={() => apply({type:"release/start"})}>Retry release</Button>}/></DividedList>}
      {lifecycle.release.status === "verified" && lifecycle.release.evidence && <StatusPill><Check size={14} aria-hidden="true"/>Smoke checks passed</StatusPill>}
    </section>}
    {questions.length > 0 && <section className="lifecycle-section" aria-label="Delivery questions"><PanelContentHeader title="Questions"/><DividedList>{questions.map((q: any) => <Question key={q.id} threadId={thread.id} question={q} members={thread.members} currentUserId={currentUserId} apply={apply} enabled={!!command}/>)}</DividedList></section>}
    {findings.length > 0 && <section className="lifecycle-section" aria-label="Lifecycle signals"><PanelContentHeader title="Signals"/><DividedList>{findings.map((finding: any) => <Finding key={finding.id} threadId={thread.id} finding={finding} apply={apply} enabled={!!command}/>)}</DividedList></section>}
    {error && <p role="alert">{error}</p>}
  </div>;
}
function Question({threadId,question:q,members,currentUserId,apply,enabled}:{threadId:string;question:any;members:any[];currentUserId:string;apply:Apply;enabled:boolean}) {
  const [answer,setAnswer,clearAnswer]=useLocalDraft([threadId,"question",q.versionId,q.id,currentUserId,"answer"]);
  const [error,setError]=useState("");
  const assignee = memberName(members, q.assigneeId, "an authorized teammate");
  return <DetailRow icon={<MessageCircleQuestion size={16}/>} title={q.text} meta={q.status === "answered" ? `Answered by ${assignee}` : undefined} actions={q.status !== "answered" && <PillPicker value={q.assigneeId} ariaLabel="Assign question" disabled={!enabled} onChange={assigneeId=>apply({type:"question/reassign",id:q.id,assigneeId})} options={members.map(m=>({value:m.id,label:m.name}))}/>}>
    {q.evidence && <EvidenceDisclosure label="Context"><p>{q.evidence}</p></EvidenceDisclosure>}
    {q.status === "answered" ? <p>{q.answer}</p> : q.assigneeId === currentUserId && enabled && <ChatComposer label="Answer" value={answer} submitLabel="Answer" error={error} textareaProps={{placeholder:"Your answer…",onChange:e=>setAnswer(e.target.value)}} onSubmit={async ()=>{setError("");if(await apply({type:"question/answer",id:q.id,actorId:currentUserId,answer},setError)) clearAnswer();}}/>}
  </DetailRow>;
}
function Finding({threadId,finding:f,apply,enabled}:{threadId:string;finding:any;apply:Apply;enabled:boolean}) {
  const [editing,setEditing]=useState(false);
  const [error,setError]=useState("");
  const [resolution,setResolution,clearResolution]=useLocalDraft([threadId,"finding",f.versionId,f.id,"resolution"]);
  return <DetailRow icon={<Activity size={16}/>} title={f.title} meta={`${f.stage} · ${f.status}${f.remediationVersionId ? ` · Fix in ${f.remediationVersionId}` : ""}`} actions={<>
    {f.status !== "resolved" && f.scope === "agreed" && !f.remediationVersionId && enabled && <Button size="sm" variant="secondary" onClick={()=>apply({type:"finding/fix",id:f.id})}>Fix in scope</Button>}
    {f.status !== "resolved" && enabled && <PanelAddAction label="Record resolution" open={editing} onToggle={()=>setEditing(!editing)}/>}
  </>}>
    <EvidenceDisclosure><p>{f.evidence}</p>{f.resolution && <p>{f.resolution}</p>}</EvidenceDisclosure>
    {editing && <ChatComposer label="Resolution evidence" value={resolution} submitLabel="Save resolution" error={error} textareaProps={{placeholder:"What changed and how was it checked?",onChange:e=>setResolution(e.target.value)}} onSubmit={async ()=>{setError("");if(await apply({type:"finding/resolve",id:f.id,resolution},setError)){setEditing(false);clearResolution();}}}/>}
  </DetailRow>;
}

export function LifecycleQuestions({thread,command,currentUserId}:{thread:ThreadDetail;command:ThreadCommand;currentUserId:string}) {
 const [error,setError]=useState("");
 const questions=lifecycleFor(thread).questions.filter((q:any)=>q.status === "open");
 if(!questions.length)return null;
 function apply(action:Action,onFormError?:(message:string)=>void){return runLifecycleAction(action,()=>{const [name,payload]=lifecycleCommand(action);return command(name,name === "release" ? {...payload,acceptanceOperationId:thread.acceptanceOperationId}:payload);},setError,onFormError);}
 return <section className="lifecycle-panel" aria-label="Delivery questions"><DividedList>{questions.map((q:any)=><Question key={q.id} threadId={thread.id} question={q} members={thread.members} currentUserId={currentUserId} apply={apply} enabled />)}</DividedList>{error&&<p role="alert">{error}</p>}</section>;
}
function lifecycleCommand(action:any):[string,Record<string,unknown>]{
 switch(action.type){
  case "release/policy":return ["release_policy",{mode:action.policy}];
  case "release/start":return ["release",{}];
  case "question/answer":return ["answer_question",{questionId:action.id,answer:action.answer}];
  case "question/reassign":return ["assign_question",{questionId:action.id,assigneeId:action.assigneeId}];
  case "finding/fix":return ["feedback",{findingId:action.id}];
  case "finding/resolve":return ["resolve_finding",{findingId:action.id,summary:action.resolution}];
  default:throw new Error("This operation is unavailable.");
 }
}
