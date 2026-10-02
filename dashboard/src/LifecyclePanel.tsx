import { useState } from "react";
import { Popover } from "@base-ui/react/popover";
import { Check, Clock, AlertCircle, ChevronDown, MessageCircle, Activity } from "lucide-react";
import { Button } from "@/components/ui/button";
import { DividedList } from "./components/DividedList";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { lifecycleFor, updateLifecycle } from "./lifecycle.mjs";
import { currentUserId } from "./approval-identity.mjs";
import "./lifecycle-panel.css";

type Thread = Parameters<typeof lifecycleFor>[0];
type Action = Parameters<typeof updateLifecycle>[1];
type Props = { thread: Thread; update?: (thread: Thread) => void; context?: "prototype" | "release"; versionId?: string };
export const releaseStateLabels: Record<string, string> = {
  "awaiting-approval": "Awaiting approval", held: "Held", ready: "Ready to release", deploying: "Deploying", verifying: "Verifying", verified: "Verified", "recovery-required": "Recovery required",
};

export function CheckEvidenceRow({ label, status, evidence }: { label: string; status: string; evidence?: string }) {
  const Icon = ["passed", "ready", "resolved", "verified"].includes(status) ? Check : ["failed", "recovery-required"].includes(status) ? AlertCircle : Clock;
  return <li className="lifecycle-check"><Icon size={15} aria-hidden="true" /><div><span>{label}</span>{evidence && <details><summary>Evidence</summary><p>{evidence}</p></details>}</div><span className="lifecycle-meta">{status.replaceAll("-", " ")}</span></li>;
}

export function LifecyclePanel({ thread, update, context = "prototype", versionId }: Props) {
  const lifecycle = lifecycleFor(thread);
  const selected = versionId || lifecycle.currentVersionId;
  const [error, setError] = useState("");
  const questions = lifecycle.questions.filter((q: any) => q.versionId === selected);
  const findings = lifecycle.findings.filter((f: any) => f.versionId === selected);
  function apply(action: Action) {
    try { update?.(updateLifecycle(thread, action)); setError(""); }
    catch (e) { setError((e as Error).message); }
  }
  return <div className="lifecycle-panel compact-controls">
    {context === "release" && <section aria-label="Release progress" className="lifecycle-section">
      <div className="lifecycle-release-line"><strong>{releaseStateLabels[lifecycle.release.status]}</strong>
        <Popover.Root><Popover.Trigger render={<Button size="sm" variant="secondary" disabled={!update} />}>{({auto:"Automatic",hold:"On hold",manual:"Release manually"} as Record<string,string>)[lifecycle.release.policy]}<ChevronDown size={14}/></Popover.Trigger>
          <Popover.Portal><Popover.Positioner sideOffset={6} align="end"><Popover.Popup className="lifecycle-options">
            {[['auto','Automatic'],['hold','Hold'],['manual','Release manually']].map(([value,label]) => <Popover.Close key={value} render={<Button size="sm" variant="ghost" onClick={() => apply({type:"release/policy",policy:value})}/>}>{label}</Popover.Close>)}
          </Popover.Popup></Popover.Positioner></Popover.Portal>
        </Popover.Root>
      </div>
      {lifecycle.release.status === "ready" && <Button size="sm" disabled={!update} onClick={() => apply({type:"release/start"})}>Release</Button>}
      {lifecycle.release.status === "recovery-required" && <div><p>{lifecycle.release.evidence || "Smoke checks failed."}</p><Button size="sm" variant="secondary" disabled={!update || lifecycle.release.policy === "hold"} onClick={() => apply({type:"release/start"})}>Retry release</Button></div>}
      {lifecycle.release.status === "verified" && lifecycle.release.evidence && <details><summary>Smoke checks passed</summary><p>{lifecycle.release.evidence}</p></details>}
    </section>}
    {questions.length > 0 && <section className="lifecycle-section" aria-label="Delivery questions"><PanelContentHeader title="Questions"/><DividedList>{questions.map((q: any) => <Question key={q.id} question={q} members={thread.members} apply={apply} enabled={!!update}/>)}</DividedList></section>}
    {findings.length > 0 && <section className="lifecycle-section" aria-label="Lifecycle signals"><PanelContentHeader title="Signals"/><DividedList>{findings.map((finding: any) => <Finding key={finding.id} finding={finding} apply={apply} enabled={!!update}/>)}</DividedList></section>}
    {error && <p role="alert">{error}</p>}
  </div>;
}
function Question({question:q,members,apply,enabled}:{question:any;members:any[];apply:(action:Action)=>void;enabled:boolean}) {
  const [answer,setAnswer]=useState("");
  return <li className="lifecycle-item"><MessageCircle size={16} aria-hidden="true"/><div className="lifecycle-item-body"><p>{q.text}</p>
    {q.evidence && <details><summary>Context</summary><p>{q.evidence}</p></details>}
    {q.status === "answered" ? <><p>{q.answer}</p><span className="lifecycle-meta">Answered by {members.find(m=>m.id===q.assigneeId)?.name || q.assigneeId}</span></> : <>
      <Popover.Root><Popover.Trigger render={<Button size="sm" variant="secondary" disabled={!enabled}/>}>{members.find(m=>m.id===q.assigneeId)?.name || "You"}<ChevronDown size={12}/></Popover.Trigger><Popover.Portal><Popover.Positioner sideOffset={6}><Popover.Popup className="lifecycle-options">{members.map(m=><Popover.Close key={m.id} render={<Button size="sm" variant="ghost" onClick={()=>apply({type:"question/reassign",id:q.id,assigneeId:m.id})}/>}>{m.name}</Popover.Close>)}</Popover.Popup></Popover.Positioner></Popover.Portal></Popover.Root>
      {q.assigneeId === currentUserId && enabled && <form onSubmit={e=>{e.preventDefault();apply({type:"question/answer",id:q.id,actorId:currentUserId,answer});setAnswer("");}}><textarea aria-label="Answer" placeholder="Your answer…" value={answer} onChange={e=>setAnswer(e.target.value)} rows={2} maxLength={4000}/><Button size="sm" disabled={!answer.trim()}>Answer</Button></form>}
    </>}
  </div></li>;
}
function Finding({finding:f,apply,enabled}:{finding:any;apply:(action:Action)=>void;enabled:boolean}) {
  const [editing,setEditing]=useState(false); const [resolution,setResolution]=useState("");
  return <li className="lifecycle-item"><Activity size={16} aria-hidden="true"/><div className="lifecycle-item-body"><p>{f.title}</p><span className="lifecycle-meta">{f.stage} · {f.status}</span><details><summary>Evidence</summary><p>{f.evidence}</p>{f.resolution && <p>{f.resolution}</p>}</details>
    {f.status !== "resolved" && f.scope === "agreed" && !f.remediationVersionId && enabled && <Button size="sm" variant="secondary" onClick={()=>apply({type:"finding/fix",id:f.id})}>Fix in scope</Button>}
    {f.remediationVersionId && <span className="lifecycle-meta"> Fix in {f.remediationVersionId}</span>}
    {f.status !== "resolved" && enabled && (!editing ? <Button size="sm" variant="secondary" onClick={()=>setEditing(true)}>Record resolution</Button> : <form onSubmit={e=>{e.preventDefault();apply({type:"finding/resolve",id:f.id,resolution});setEditing(false);}}><textarea aria-label="Resolution evidence" placeholder="What changed and how was it checked?" rows={2} value={resolution} onChange={e=>setResolution(e.target.value)} maxLength={4000}/><div><Button size="sm" disabled={!resolution.trim()}>Save resolution</Button><Button size="sm" variant="ghost" onClick={()=>setEditing(false)}>Cancel</Button></div></form>)}
  </div></li>;
}

export function LifecycleQuestions({thread,update}: {thread:Thread;update:(thread:Thread)=>void}) {
 const [error,setError]=useState("");
 const questions=lifecycleFor(thread).questions.filter((q:any)=>q.status === "open");
 if (!questions.length) return null;
 function apply(action:Action) { try {update(updateLifecycle(thread,action));setError("");} catch(e) {setError((e as Error).message);} }
 return <section className="lifecycle-panel compact-controls" aria-label="Delivery questions"><DividedList>{questions.map((q:any)=><Question key={q.id} question={q} members={thread.members} apply={apply} enabled/>)}</DividedList>{error && <p role="alert">{error}</p>}</section>;
}
