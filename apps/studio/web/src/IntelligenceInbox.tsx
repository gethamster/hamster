import { useEffect,useState } from "react";
import { CheckCheck,MessageCircle,Clock } from "lucide-react";
import { Button } from "./components/ui/button";
import { DetailRow } from "./components/DetailRow";
import { DividedList } from "./components/DividedList";
import { ChatComposer } from "./components/ChatComposer";
import { EvidenceDisclosure } from "./components/EvidenceDisclosure";
import { useLocalDraft } from "./components/useLocalDraft";
import { apiSession,post } from "./api";
import { durableAction,intelligenceOperation,pendingOperation,type IntelligenceDecision,type NativeInput,type AutomationRequest } from "./agent-intelligence";

type InboxItems={decisions?:IntelligenceDecision[];inputs?:NativeInput[];automation?:AutomationRequest[]};
/** The items still waiting on a reply: the ones the inbox shows. */
export function pendingInbox({decisions=[],inputs=[],automation=[]}:InboxItems) {
  return {
    decisions:decisions.filter(item=>item.state==="pending"),
    inputs:inputs.filter(item=>["pending","submitting"].includes(item.state)),
    automation:automation.filter(item=>item.state==="pending"),
  };
}
export function IntelligenceInbox({orgId,conversationId,onReplied,...items}:InboxItems&{orgId:string;conversationId?:string;onReplied:()=>void}) {
  const {decisions:pendingDecisions,inputs:pendingInputs,automation:pendingAutomation}=pendingInbox(items);
  if(!pendingDecisions.length&&!pendingInputs.length&&!pendingAutomation.length)return null;
  return <DividedList aria-label="Needs you">
    {pendingAutomation.map(item=><Automation key={item.id} orgId={orgId} request={item} onReplied={onReplied}/>)}
    {pendingDecisions.map(item=><Decision key={item.id} orgId={orgId} decision={item} onReplied={onReplied}/>)}
    {conversationId&&pendingInputs.map(item=><Input key={item.id||item.inputRequestId} conversationId={conversationId} input={item} onReplied={onReplied}/>)}
  </DividedList>;
}
function Decision({orgId,decision:d,onReplied}:{orgId:string;decision:IntelligenceDecision;onReplied:()=>void}) {
  const [answer,setAnswer,clearAnswer]=useLocalDraft([orgId,"decision",d.id,"answer"]);
  const [busy,setBusy]=useState(false);const [error,setError]=useState("");
  const identity=`decision:${d.id}`;
  const cached=pendingOperation<{decision:string;answer?:string}>(identity);
  useEffect(()=>{if(cached?.value.answer)setAnswer(cached.value.answer);},[d.id]);
  const assigned=d.respondentId===apiSession()?.user.id;
  const enabled=assigned&&d.canReply&&!busy;
  async function reply(decision:"approve"|"deny"|"answer"){
    if(!enabled)return;setBusy(true);setError("");
    try {const value={id:d.id,decision,...(decision==="answer"?{answer}: {})};await durableAction(identity,value,pending=>intelligenceOperation(orgId,d.targetId,"decision.reply",{...pending.value,operationId:pending.operationId}));clearAnswer();onReplied();}
    catch(cause){setError((cause as Error).message);}finally{setBusy(false);}
  }
  return <DetailRow icon={d.kind==="approval"?<CheckCheck size={17}/>:<MessageCircle size={17}/>} title={d.question} meta={`${d.targetTitle||"Work"} · v${d.targetVersion}`} actions={d.kind==="approval"&&assigned&&<div className="flex gap-2"><Button size="sm" variant="outline" disabled={!enabled||!!cached&&cached.value.decision!=="deny"} onClick={()=>void reply("deny")}>Decline</Button><Button size="sm" disabled={!enabled||!!cached&&cached.value.decision!=="approve"} onClick={()=>void reply("approve")}>Approve</Button></div>}>
    <EvidenceDisclosure label="Requested action"><p>{d.action}</p><p>Expires {new Date(d.expiresAt).toLocaleString()}</p><p className="break-all">Operation {d.operationId}</p></EvidenceDisclosure>
    {assigned&&d.kind!=="approval"&&<ChatComposer value={answer} label="Answer decision" submitLabel="Answer" disabled={!enabled} textareaProps={{placeholder:"Your answer…",readOnly:!!pendingOperation(identity),onChange:event=>setAnswer(event.target.value)}} onSubmit={()=>void reply("answer")}/>}
    {d.unavailableReason&&assigned&&<p role="status">{d.unavailableReason}</p>}{error&&<p role="alert">{error}</p>}
  </DetailRow>;
}
function Input({conversationId,input:i,onReplied}:{conversationId:string;input:NativeInput;onReplied:()=>void}) {
  const [answer,setAnswer,clearAnswer]=useLocalDraft([conversationId,"native-input",i.inputRequestId,"answer"]);
  const [busy,setBusy]=useState(false);const [error,setError]=useState("");
  const identity=`native-input:${conversationId}:${i.inputRequestId}`;
  const cached=pendingOperation<{inputRequestId:string;value:{optionId?:string;text?:string}}>(identity);
  useEffect(()=>{if(cached?.value.value.text)setAnswer(cached.value.value.text);},[i.inputRequestId]);
  const action=i.action||i.nativeRequest?.action;
  async function reply(value:{optionId?:string;text?:string}){
    if(!i.canReply||busy)return;setBusy(true);setError("");
    try {await durableAction(identity,{inputRequestId:i.inputRequestId,value},pending=>post(`/api/v1/conversations/${encodeURIComponent(conversationId)}/inputs`,{...pending.value,operationId:pending.operationId}));clearAnswer();onReplied();}
    catch(cause){setError((cause as Error).message);}finally{setBusy(false);}
  }
  const options=i.options||[];
  return <DetailRow icon={i.kind==="tool-approval"?<CheckCheck size={17}/>:<MessageCircle size={17}/>} title={i.prompt||i.title} meta={i.targetVersion?`v${i.targetVersion}`:undefined}>
    {action&&<EvidenceDisclosure label="Requested action"><p>{action.toolName||action.kind}</p>{action.input!==undefined&&<pre className="whitespace-pre-wrap break-all text-sm">{JSON.stringify(action.input,null,2)}</pre>}</EvidenceDisclosure>}
    {i.canReply&&options.length>0&&<div className="flex flex-wrap gap-2">{options.map(option=><Button key={option.id} size="sm" variant="outline" disabled={busy||!!cached&&cached.value.value.optionId!==option.id} onClick={()=>void reply({optionId:option.id})}>{option.label}</Button>)}</div>}
    {i.canReply&&(i.allowFreeform||options.length===0&&i.display==="text")&&<ChatComposer value={answer} label="Answer Chief" submitLabel={cached?"Retry answer":"Answer"} disabled={busy} textareaProps={{placeholder:"Your answer…",readOnly:!!pendingOperation(identity),onChange:event=>setAnswer(event.target.value)}} onSubmit={()=>void reply({text:answer})}/>}
    {i.unavailableReason&&<p role="status">{i.unavailableReason}</p>}{error&&<p role="alert">{error}</p>}
  </DetailRow>;
}

function Automation({orgId,request:r,onReplied}:{orgId:string;request:AutomationRequest;onReplied:()=>void}) {
  const [busy,setBusy]=useState(false);const [error,setError]=useState("");
  const identity=`automation:${r.id}`;const cached=pendingOperation<{id:string;decision:string}>(identity);
  const assigned=r.assignedTo===apiSession()?.user.id;const enabled=assigned&&r.canAuthorize&&!busy;
  const p=r.proposal;const days=["","Mon","Tue","Wed","Thu","Fri","Sat","Sun"];
  async function resolve(decision:"authorize"|"deny"){
    if(!enabled)return;setBusy(true);setError("");
    try{await durableAction(identity,{id:r.id,decision},pending=>intelligenceOperation(orgId,r.targetId,"automation.authorize",{...pending.value,operationId:pending.operationId}));onReplied();}
    catch(cause){setError((cause as Error).message);}finally{setBusy(false);}
  }
  return <DetailRow icon={<Clock size={17}/>} title={p.intent==="routine"?"Authorize routine":"Authorize work"} meta={`${r.targetName} · v${p.targetVersion}`}>
    <p>{typeof p.arguments.prompt==="string"?p.arguments.prompt:p.action}</p>
    {p.intent==="routine"&&(p.trigger?.kind==="signals.finding.created.v1"?<p>When a new finding is reported</p>:<p>{p.localTime} · {p.timezone} · {p.weekdays?.map(day=>days[day]).join(", ")}</p>)}
    <p>{p.maxInvocations} {p.maxInvocations===1?"invocation":"invocations"} · {p.maxModelCalls} model calls each · Expires {new Date(r.expiresAt).toLocaleString()}</p>
    <EvidenceDisclosure label="Authorization scope"><p>{p.trigger?.kind==="signals.finding.created.v1"?(p.arguments.readOnly===true?"Investigate findings on this work":"Investigate findings and send feedback on this work"):p.action}</p>{r.approvedReadSources?.map(source=><p key={source.id}>{source.name} · v{source.version} · Read only</p>)}<p>{p.maxInputBytes.toLocaleString()} input bytes · {p.maxOutputBytes.toLocaleString()} output bytes · {p.maxAttempts} attempts</p><pre className="whitespace-pre-wrap break-all text-sm">{JSON.stringify(p.arguments,null,2)}</pre></EvidenceDisclosure>
    {assigned&&<div className="flex gap-2"><Button size="sm" disabled={!enabled||!!cached&&cached.value.decision!=="authorize"} onClick={()=>void resolve("authorize")}>Authorize</Button><Button variant="outline" size="sm" disabled={!enabled||!!cached&&cached.value.decision!=="deny"} onClick={()=>void resolve("deny")}>Deny</Button></div>}
    {r.unavailableReason&&<p role="status">{r.unavailableReason}</p>}{error&&<p role="alert">{error}</p>}
  </DetailRow>;
}
