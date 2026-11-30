import { useEffect,useState } from "react";
import { CheckCheck,ExternalLink,MessageCircleQuestion } from "lucide-react";
import { Button } from "./components/ui/button";
import { DetailRow } from "./components/DetailRow";
import { DividedList } from "./components/DividedList";
import { ChatComposer } from "./components/ChatComposer";
import { EvidenceDisclosure } from "./components/EvidenceDisclosure";
import { useLocalDraft } from "./components/useLocalDraft";
import { post } from "./api";
import { durableAction,pendingOperation,type NativeInput } from "./agent-intelligence";
import { userMessage } from "./api-errors.mjs";
import { runAction } from "./run-action";

type InboxItems={inputs?:NativeInput[]};
/** The items still waiting on a reply: the ones the inbox shows. */
export function pendingInbox({inputs=[]}:InboxItems) {
  return {inputs:inputs.filter(item=>["pending","submitting"].includes(item.state))};
}
export function IntelligenceInbox({conversationId,onReplied,...items}:InboxItems&{conversationId?:string;onReplied:()=>void}) {
  const {inputs:pendingInputs}=pendingInbox(items);
  if(!conversationId||!pendingInputs.length)return null;
  return <DividedList aria-label="Needs you">
    {pendingInputs.map(item=><Input key={item.id||item.inputRequestId} conversationId={conversationId} input={item} onReplied={onReplied}/>)}
  </DividedList>;
}
function Input({conversationId,input:i,onReplied}:{conversationId:string;input:NativeInput;onReplied:()=>void}) {
  const [answer,setAnswer,clearAnswer]=useLocalDraft([conversationId,"native-input",i.inputRequestId,"answer"]);
  const [busy,setBusy]=useState(false);const [error,setError]=useState("");const [answerError,setAnswerError]=useState("");
  const identity=`native-input:${conversationId}:${i.inputRequestId}`;
  const cached=pendingOperation<{inputRequestId:string;value:{optionId?:string;text?:string}}>(identity);
  useEffect(()=>{if(cached?.value.value.text)setAnswer(cached.value.value.text);},[i.inputRequestId]);
  const action=i.action||i.nativeRequest?.action;
  async function reply(value:{optionId?:string;text?:string}){
    if(!i.canReply||busy)return;setBusy(true);setError("");setAnswerError("");
    const sent=await runAction(()=>durableAction(identity,{inputRequestId:i.inputRequestId,value},pending=>post(`/api/v1/conversations/${encodeURIComponent(conversationId)}/inputs`,{...pending.value,operationId:pending.operationId})),value.text===undefined
      // An option is a button: a refusal toasts. A kept operation (outcome unknown) stays at the row's end, where the option retries it.
      ? {toastId:"intelligence:answer",describe:failure=>{if(!pendingOperation(identity))return userMessage(failure);setError(userMessage(failure));return null;}}
      // A free-text answer is a form: any failure stays in the composer's slot.
      : {onFormError:setAnswerError});
    setBusy(false);
    if(sent==="ok"){clearAnswer();onReplied();}
  }
  const options=i.options||[];
  const question=i.kind==="question";
  // A question reads as its one line with its links and options.
  return <DetailRow icon={i.kind==="tool-approval"?<CheckCheck size={17}/>:<MessageCircleQuestion size={17}/>} title={question?i.question||i.prompt:i.prompt||i.title} meta={question?undefined:i.targetVersion?`v${i.targetVersion}`:undefined}>
    {question&&!!i.links?.length&&<div className="flex min-w-0 flex-wrap gap-2">{i.links.map(link=><Button key={link.url} nativeButton={false} size="xs" variant="ghost" className="h-auto min-h-(--height-control-xs) max-w-full py-0.5 text-left whitespace-normal wrap-anywhere" render={<a href={link.url} target="_blank" rel="noopener noreferrer"/>}><ExternalLink/>{link.label}</Button>)}</div>}
    {!question&&action&&<EvidenceDisclosure label="Requested action"><p>{action.toolName||action.kind}</p>{action.input!==undefined&&<pre className="whitespace-pre-wrap break-all text-sm">{JSON.stringify(action.input,null,2)}</pre>}</EvidenceDisclosure>}
    {i.canReply&&options.length>0&&<div className="flex min-w-0 flex-wrap gap-2">{options.map(option=><Button key={option.id} size="sm" variant="outline" className="h-auto min-h-(--height-control) max-w-full py-1.5 text-left whitespace-normal wrap-anywhere" disabled={busy||!!cached&&cached.value.value.optionId!==option.id} onClick={()=>void reply({optionId:option.id})}>{option.label}</Button>)}</div>}
    {i.canReply&&(i.allowFreeform||options.length===0&&i.display==="text")&&<ChatComposer value={answer} label="Answer Chief" submitLabel={cached?"Retry answer":"Answer"} disabled={busy} error={answerError} textareaProps={{placeholder:"Your answer…",readOnly:!!pendingOperation(identity),onChange:event=>setAnswer(event.target.value)}} onSubmit={()=>void reply({text:answer})}/>}
    {i.unavailableReason&&<p role="status">{i.unavailableReason}</p>}{error&&<p role="alert">{error}</p>}
  </DetailRow>;
}
