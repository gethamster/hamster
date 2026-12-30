import { useEffect,useState,useSyncExternalStore } from "react";
import { CheckCheck,ExternalLink,MessageCircleQuestion } from "lucide-react";
import { Button } from "./components/ui/button";
import { Badge } from "./components/ui/badge";
import { DetailRow } from "./components/DetailRow";
import { DividedList } from "./components/DividedList";
import { ChatComposer } from "./components/ChatComposer";
import { EvidenceDisclosure } from "./components/EvidenceDisclosure";
import { useLocalDraft } from "./components/useLocalDraft";
import { ApiError,post } from "./api";
import { durableAction,pendingOperation,type NativeInput } from "./agent-intelligence";
import { userMessage } from "./api-errors.mjs";
import { runAction } from "./run-action";
import { isHeldInput,isRecommendedOption,sortRecommendedFirst } from "./chief/ask-questions.mjs";

// Synchronizes in-flight submission and pendingOperation changes across sibling controls
// (e.g. option pills in IntelligenceInbox, AskQuestionsFlow, and ChiefAnswerComposer).
const inFlightInputs=new Set<string>();
// Answers the server said it recorded and could not send yet (`answer_saved`).
const savedInputs=new Set<string>();
const inputListeners=new Set<()=>void>();
let inputRevision=0;
export function notifyInputChange(){inputRevision++;for(const listener of inputListeners)listener();}
export function beginInputFlight(identity:string){inFlightInputs.add(identity);notifyInputChange();}
export function endInputFlight(identity:string){inFlightInputs.delete(identity);notifyInputChange();}
function subscribeInputs(listener:()=>void){inputListeners.add(listener);return ()=>{inputListeners.delete(listener);};}
/** Notes a failed send. `true`: the answer is recorded all the same, so it is no failure to show. */
export function noteSavedAnswer(identity:string,cause:unknown){
  const saved=cause instanceof ApiError&&cause.code==="answer_saved";
  if(saved)savedInputs.add(identity);
  return saved;
}
/** Whether this browser's kept answer to `input` is recorded: the send said so, or the question
 * carries its operation, as it does after a reload. */
export function isAnswerSaved(identity:string,input:NativeInput){
  const kept=pendingOperation(identity);
  return !!kept&&!inFlightInputs.has(identity)&&(savedInputs.has(identity)||input.operationId===kept.operationId);
}
/** Beside a recorded answer that Chief does not have yet. Its button is `SEND_SAVED_ANSWER`. */
export function SavedAnswerNote({className="m-0 text-xs text-muted-foreground"}:{className?:string}){
  return <p role="status" className={className}>Your answer is saved. Chief gets it as soon as it can be reached.</p>;
}
export const SEND_SAVED_ANSWER="Send now";
export function useInputSync(identity:string,input:NativeInput){
  useSyncExternalStore(subscribeInputs,()=>inputRevision);
  return {
    busy:inFlightInputs.has(identity),
    cached:pendingOperation<{inputRequestId:string;value:{optionId?:string;text?:string}}>(identity),
    saved:isAnswerSaved(identity,input),
  };
}

type InboxItems={inputs?:NativeInput[]};
/** The items still waiting on a reply: the ones the inbox shows. */
export function pendingInbox({inputs=[]}:InboxItems) {
  return {inputs:inputs.filter(item=>["pending","submitting"].includes(item.state)&&!isHeldInput(item))};
}
export function isFreeformInput(input:NativeInput):boolean {
  return input.canReply&&(Boolean(input.allowFreeform)||((input.options?.length??0)===0&&input.display==="text"));
}
/** `onWriting`: the person begins to write an answer. */
export function IntelligenceInbox({conversationId,onReplied,onWriting,inlineFreeform=true,excludeInputIds,onOpenQuestionFlow,...items}:InboxItems&{conversationId?:string;onReplied:()=>void;onWriting?:()=>void;inlineFreeform?:boolean;excludeInputIds?:Set<string>;onOpenQuestionFlow?:(input:NativeInput)=>void}) {
  const {inputs:allPending}=pendingInbox(items);
  const pendingInputs=excludeInputIds?.size?allPending.filter(item=>!excludeInputIds.has(item.id||item.inputRequestId)):allPending;
  if(!conversationId||!pendingInputs.length)return null;
  return <DividedList aria-label="Needs you">
    {pendingInputs.map(item=><Input key={item.id||item.inputRequestId} conversationId={conversationId} input={item} inlineFreeform={inlineFreeform} onReplied={onReplied} onWriting={onWriting} onOpenQuestionFlow={onOpenQuestionFlow}/>)}
  </DividedList>;
}
export function ChiefAnswerComposer({conversationId,input:i,liftToasts,onReplied,onWriting}:{conversationId:string;input:NativeInput;liftToasts?:boolean;onReplied:()=>void;onWriting?:()=>void}) {
  const [answer,setAnswer,clearAnswer]=useLocalDraft([conversationId,"native-input",i.inputRequestId,"answer"]);
  const [answerError,setAnswerError]=useState("");
  const identity=`native-input:${conversationId}:${i.inputRequestId}`;
  const {busy,cached,saved}=useInputSync(identity,i);
  useEffect(()=>{if(cached?.value.value.text)setAnswer(cached.value.value.text);},[i.inputRequestId]);
  const optionRetryPending=!!cached&&cached.value.value.text===undefined;
  async function submit(){
    if(!i.canReply||busy||optionRetryPending||!answer.trim())return;
    inFlightInputs.add(identity);notifyInputChange();setAnswerError("");
    const sent=await runAction(()=>durableAction(identity,{inputRequestId:i.inputRequestId,value:{text:answer}},pending=>post(`/api/v1/conversations/${encodeURIComponent(conversationId)}/inputs`,{...pending.value,operationId:pending.operationId})),{onFormError:setAnswerError,describe:failure=>noteSavedAnswer(identity,failure)?null:userMessage(failure)});
    inFlightInputs.delete(identity);notifyInputChange();
    if(sent==="ok"){clearAnswer();onReplied();}
  }
  return <><ChatComposer
    value={answer}
    label="Answer Chief"
    liftToasts={liftToasts}
    submitLabel={saved&&!optionRetryPending?SEND_SAVED_ANSWER:cached&&!optionRetryPending?"Retry answer":"Answer"}
    disabled={busy||optionRetryPending}
    error={answerError}
    textareaProps={{id:"system-message",placeholder:"Answer Chief…",readOnly:!!cached,onChange:event=>setAnswer(event.target.value)}}
    onSubmit={()=>void submit()}
    onWriting={onWriting}
  />{saved&&!optionRetryPending&&<SavedAnswerNote className="m-0 mt-2 text-xs text-muted-foreground"/>}</>;
}
function Input({conversationId,input:i,inlineFreeform,onReplied,onWriting,onOpenQuestionFlow}:{conversationId:string;input:NativeInput;inlineFreeform:boolean;onReplied:()=>void;onWriting?:()=>void;onOpenQuestionFlow?:(input:NativeInput)=>void}) {
  const [answer,setAnswer,clearAnswer]=useLocalDraft([conversationId,"native-input",i.inputRequestId,"answer"]);
  const [error,setError]=useState("");const [answerError,setAnswerError]=useState("");
  const identity=`native-input:${conversationId}:${i.inputRequestId}`;
  const {busy,cached,saved}=useInputSync(identity,i);
  useEffect(()=>{if(cached?.value.value.text)setAnswer(cached.value.value.text);},[i.inputRequestId]);
  const optionRetryPending=!!cached&&cached.value.value.text===undefined;
  const action=i.action||i.nativeRequest?.action;
  async function reply(value:{optionId?:string;text?:string}){
    if(!i.canReply||busy)return;
    if(value.text!==undefined&&(optionRetryPending||!value.text.trim()))return;
    beginInputFlight(identity);setError("");setAnswerError("");
    const sent=await runAction(()=>durableAction(identity,{inputRequestId:i.inputRequestId,value},pending=>post(`/api/v1/conversations/${encodeURIComponent(conversationId)}/inputs`,{...pending.value,operationId:pending.operationId})),value.text===undefined
      // An option is a button: a refusal toasts. A kept operation (outcome unknown) stays at the row's end, where the option retries it.
      ? {toastId:"intelligence:answer",describe:failure=>{if(noteSavedAnswer(identity,failure))return null;if(!pendingOperation(identity))return userMessage(failure);setError(userMessage(failure));return null;}}
      // A free-text answer is a form: any failure stays in the composer's slot.
      : {onFormError:setAnswerError,describe:failure=>noteSavedAnswer(identity,failure)?null:userMessage(failure)});
    endInputFlight(identity);
    if(sent==="ok"){clearAnswer();onReplied();}
  }
  const options=sortRecommendedFirst(i.options||[]);
  const question=i.kind==="question";
  // A question reads as its one line with its links and options.
  return <DetailRow icon={i.kind==="tool-approval"?<CheckCheck size={17}/>:<MessageCircleQuestion size={17}/>} title={question?i.question||i.prompt:i.prompt||i.title} meta={question?undefined:i.targetVersion?`v${i.targetVersion}`:undefined}>
    {question&&!!i.links?.length&&<div className="flex min-w-0 flex-wrap gap-2">{i.links.map(link=><Button key={link.url} nativeButton={false} size="xs" variant="ghost" className="h-auto min-h-(--height-control-xs) max-w-full py-0.5 text-left whitespace-normal wrap-anywhere" render={<a href={link.url} target="_blank" rel="noopener noreferrer"/>}><ExternalLink/>{link.label}</Button>)}</div>}
    {!question&&action&&<EvidenceDisclosure label="Requested action"><p>{action.toolName||action.kind}</p>{action.input!==undefined&&<pre className="whitespace-pre-wrap break-all text-sm">{JSON.stringify(action.input,null,2)}</pre>}</EvidenceDisclosure>}
    {i.canReply&&options.length>0&&<div className="flex min-w-0 flex-wrap items-center gap-2">
      {options.map(option=><Button key={option.id} size="sm" variant="outline" className="h-auto min-h-(--height-control) max-w-full py-1.5 text-left whitespace-normal wrap-anywhere" disabled={busy||!!cached&&cached.value.value.optionId!==option.id} onClick={()=>void reply({optionId:option.id})}>
        <span>{option.label}</span>
        {isRecommendedOption(option)&&<Badge variant="secondary" className="ml-1">Recommended</Badge>}
      </Button>)}
      {question&&onOpenQuestionFlow&&<Button type="button" size="sm" variant="secondary" onClick={()=>onOpenQuestionFlow(i)}>Answer</Button>}
    </div>}
    {inlineFreeform&&isFreeformInput(i)&&<ChatComposer value={answer} label="Answer Chief" submitLabel={saved&&!optionRetryPending?SEND_SAVED_ANSWER:cached&&!optionRetryPending?"Retry answer":"Answer"} disabled={busy||optionRetryPending} error={answerError} textareaProps={{placeholder:"Your answer…",readOnly:!!cached,onChange:event=>setAnswer(event.target.value)}} onSubmit={()=>void reply({text:answer})} onWriting={onWriting}/>}
    {i.unavailableReason&&<p role="status">{i.unavailableReason}</p>}{saved&&(inlineFreeform||optionRetryPending)&&<SavedAnswerNote/>}{!saved&&error&&<p role="alert">{error}</p>}
  </DetailRow>;
}
