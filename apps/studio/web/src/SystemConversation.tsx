import { agentStreamStart, type AgentStreamCursor, agentMessages, appendAgentEvent, mergeAgentHistory, pendingMessage, receivedPendingMessage, agentResponsePending, agentResponseStage, type AgentModel, type PendingMessage } from "./agent-events";
import { agentDeliveryError } from "./agent-delivery.mjs";
import { ApiError,apiSession,consumeNdjson,post,request } from "./api";
import { useEffect,useLayoutEffect,useRef,useState } from "react";
import { History,Plus,MessageCircle,Users,Lock } from "lucide-react";
import { ChatComposer } from "./components/ChatComposer";
import { MessageBubble } from "./components/MessageBubble";
import { PageContent } from "./components/PageContent";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { PanelActions } from "./components/PanelActions";
import { PanelActionMenu } from "./components/PanelActionMenu";
import { ListPanel } from "./components/ListPanel";
import { ListRow } from "./components/ListRow";
import { useLocalDraft } from "./components/useLocalDraft";
import { Button } from "./components/ui/button";
import { durableAction,pendingOperation,useIntelligence } from "./agent-intelligence";
import { IntelligenceInbox } from "./IntelligenceInbox";
import { ConnectionRequests } from "./outbound/ConnectionRequests";
import "./system-conversation.css";

type ConversationScope="organization"|"personal";
type Conversation={id:string;orgId?:string;scope?:ConversationScope;agentSessionId?:string;title?:string;createdAt?:string;events?:any[]};
type Message={id?:string;role?:string;author?:string;text?:string;content?:string;model?:AgentModel};
export function SystemConversation({active,orgId,onConnectAgent}:{active:boolean;orgId:string;threads:any[];onOpenThread:(id:string)=>void;onConnectAgent:()=>void}) {
  const storageKey=`studio:${apiSession()?.user.id}:${orgId}:chief`;
  const [conversationId,setConversationId]=useState<string|null>(()=>{try{return sessionStorage.getItem(storageKey);}catch{return null;}});
  const [catalog,setCatalog]=useState<Conversation[]>([]);
  const [historyOpen,setHistoryOpen]=useState(false);
  const [messages,setMessages]=useState<Message[]>([]);
  const [draft,setDraft,clearDraft,copyDraftTo]=useLocalDraft([orgId,"chief",conversationId||"new","composer"]);
  const [pending,setPending]=useState(false);
  const [responding,setResponding]=useState(false);
  const [responseStage,setResponseStage]=useState('Working on it...');
  const [outbox,setOutbox]=useState<PendingMessage|null>(null);
  const [sessionEnded,setSessionEnded]=useState(false);
  const [organizationCreationDenied,setOrganizationCreationDenied]=useState(false);
  const [error,setError]=useState("");const [deliveryError,setDeliveryError]=useState("");
  const container=useRef<HTMLDivElement>(null);const stream=useRef<AbortController|null>(null);
  const events=useRef<any[]>([]);
  const streamCursor=useRef<AgentStreamCursor|null>(null);
  const awaitingDelivery=useRef<PendingMessage|undefined>(undefined);
  const followLatest=useRef(true);
  const generation=useRef(0);
  const intelligence=useIntelligence(orgId,undefined,conversationId||undefined,active&&!historyOpen);
  function publish(next:any[]){
    const changed=next!==events.current;events.current=next;
    if(changed)setMessages(agentMessages(next));
    setOutbox(current=>current&&receivedPendingMessage(next,current)?null:current);
    const waiting=agentResponsePending(next,awaitingDelivery.current);
    setResponseStage(agentResponseStage(next,awaitingDelivery.current));
    setResponding(waiting);if(!waiting)awaitingDelivery.current=undefined;
    setDeliveryError(agentDeliveryError(next,apiSession()?.user.id));
  }
  function select(id:string){stream.current?.abort();generation.current++;setPending(false);setResponding(false);setOutbox(null);awaitingDelivery.current=undefined;followLatest.current=true;setMessages([]);events.current=[];streamCursor.current=null;setError("");setDeliveryError("");setSessionEnded(false);setOrganizationCreationDenied(false);setConversationId(id);setHistoryOpen(false);try{sessionStorage.setItem(storageKey,id);}catch{}}
  async function create(scope:ConversationScope="organization",transferDraft=false){
    if(pending)return;const current=++generation.current;setPending(true);setError("");
    try {
      const conversation=await durableAction(`chief-create:${orgId}:${scope}`,{orgId,scope},operation=>post<Conversation>("/api/v1/conversations",{...operation.value,operationId:operation.operationId}));
      if(generation.current!==current)return;
      if(transferDraft)copyDraftTo([orgId,"chief",conversation.id,"composer"]);
      setCatalog(previous=>[conversation,...previous.filter(item=>item.id!==conversation.id)]);select(conversation.id);
    }
    catch(cause){if(generation.current===current){
      const denied=scope==="organization"&&cause instanceof ApiError&&cause.status===403;
      if(scope==="organization")setOrganizationCreationDenied(denied);
      setError(denied?"You don’t have permission to start an organization conversation.":(cause as Error).message);
    }}
    finally{if(generation.current===current)setPending(false);}
  }
  useEffect(()=>{
    if(!active||!orgId)return;let disposed=false;const current=generation.current;
    async function load(){try{
      const rows=await request<Conversation[]>(`/api/v1/conversations?orgId=${encodeURIComponent(orgId)}&chief=true`);
      if(disposed||generation.current!==current)return;
      if(conversationId&&!rows.some(item=>item.id===conversationId)){
        try {
          const saved=await request<Conversation>(`/api/v1/conversations/${conversationId}`);
          if(disposed||generation.current!==current)return;
          if(saved.orgId===orgId&&(saved.scope==="personal"||saved.scope==="organization")){setCatalog([{id:saved.id,orgId:saved.orgId,scope:saved.scope},...rows]);return;}
        } catch(cause){if(!(cause instanceof ApiError)||![403,404].includes(cause.status))throw cause;}
      }
      if(disposed||generation.current!==current)return;setCatalog(rows);
      if(!conversationId||!rows.some(item=>item.id===conversationId)){if(rows.length){select(rows[0].id);}else{await create();}}
    }catch(cause){if(!disposed&&generation.current===current)setError((cause as Error).message);}}
    void load();return()=>{disposed=true;};
  },[active,orgId,historyOpen]);
  useEffect(()=>{
    if(!active||!conversationId||historyOpen)return;const abort=new AbortController();
    const identity=pendingOperation<{text:string}>(`chief-message:${conversationId}`);if(identity)setDraft(identity.value.text);
    let loading=false;
    const load=async()=>{if(loading)return;loading=true;try{
      const conversation=await request(`/api/v1/conversations/${conversationId}`,{signal:abort.signal});
      if(!abort.signal.aborted){
        const cursor=conversation.streamCursor as AgentStreamCursor|undefined;
        if(cursor&&(streamCursor.current?.sessionId!==cursor.sessionId||cursor.nextIndex>streamCursor.current.nextIndex))streamCursor.current=cursor;
        publish(mergeAgentHistory(events.current,conversation.events||[]));
      }
    }catch(cause){if(!abort.signal.aborted)setError((cause as Error).message);}finally{loading=false;}};
    void load();const timer=window.setInterval(()=>{if(!document.hidden)void load();},3000);
    return()=>{abort.abort();window.clearInterval(timer);stream.current?.abort();};
  },[active,conversationId,historyOpen]);
  useLayoutEffect(()=>{if(active&&container.current&&followLatest.current)container.current.scrollTop=container.current.scrollHeight;},[active,messages,outbox,responding]);
  async function send(){
    if(!conversationId||pending||responding||sessionEnded||!draft.trim())return;setPending(true);setResponding(true);followLatest.current=true;setError("");setDeliveryError("");
    const current=generation.current;stream.current?.abort();const controller=new AbortController();stream.current=controller;
    const ownsDelivery=()=>generation.current===current&&stream.current===controller;
    const isCurrent=()=>!controller.signal.aborted&&ownsDelivery();
    const resume=streamCursor.current;
    async function observe(sessionId?:string){
      try{
        // The stream belongs to the current runtime session, not all persisted generations.
        let nextIndex=agentStreamStart(resume,sessionId);
        const query=new URLSearchParams({startIndex:String(nextIndex)});
        if(sessionId)query.set('sessionId',sessionId);
        await consumeNdjson(`/api/v1/conversations/${conversationId}/stream?${query}`,event=>{
          if(!isCurrent()||event.$eve)return;
          nextIndex++;
          if(sessionId&&(streamCursor.current?.sessionId!==sessionId||nextIndex>streamCursor.current.nextIndex))streamCursor.current={sessionId,nextIndex};
          publish(appendAgentEvent(events.current,event));
          if(event.error)setError(typeof event.error==="string"?event.error:"Agent execution failed.");
        },controller.signal);
        if(isCurrent()){intelligence.refresh();const latest=await request(`/api/v1/conversations/${conversationId}`,{signal:controller.signal});if(isCurrent())publish(mergeAgentHistory(events.current,latest.events||[]));}
      }catch(cause){if(isCurrent()&&(cause as Error).name!=="AbortError")setError((cause as Error).message);}
    }
    try{
      const receipt=await durableAction(`chief-message:${conversationId}`,{text:draft},operation=>{
        const waiting=pendingMessage(events.current,operation.value.text);
        awaitingDelivery.current=waiting;setOutbox(waiting);
        return post(`/api/v1/conversations/${conversationId}/messages`,{...operation.value,operationId:operation.operationId});
      });
      if(!ownsDelivery())return;clearDraft();setResponseStage(agentResponseStage(events.current,awaitingDelivery.current));
      // Delivery is complete; observing future events may never reach EOF.
      if(isCurrent())void observe(receipt.agentSessionId);
    }catch(cause){if(isCurrent()&&(cause as Error).name!=="AbortError"){
      setError((cause as Error).message);
      awaitingDelivery.current=undefined;setOutbox(null);setResponding(agentResponsePending(events.current));
      setSessionEnded(cause instanceof ApiError&&cause.status===410&&cause.code==="agent_session_ended");
    }}
    finally{if(ownsDelivery())setPending(false);}
  }
  const selected=catalog.find(item=>item.id===conversationId);
  const recoveryScope=selected?.scope==="personal"||selected?.scope==="organization"?selected.scope:undefined;
  function recover(){if(recoveryScope)void create(recoveryScope,true);}
  const creationRecovery=!conversationId&&organizationCreationDenied;
  const recoveryAction=creationRecovery?{label:"Start personal conversation",onSelect:()=>void create("personal",true)}:sessionEnded&&recoveryScope?{label:"Start new conversation",onSelect:recover}:undefined;
  const scopeLabel=(scope?:ConversationScope)=>scope==="organization"?"Organization":scope==="personal"?"Personal":undefined;
  const actions=<div className="flex items-center gap-2"><div className="flex items-center gap-0.5"><PanelActions ariaLabel="Chief conversations" items={[{label:"Conversation history",icon:History,active:historyOpen,onClick:()=>setHistoryOpen(value=>!value)}]}/><PanelActionMenu label="New conversation" icon={Plus} disabled={pending} items={[{label:"New organization conversation",icon:Users,onSelect:()=>void create("organization")},{label:"New personal conversation",icon:Lock,onSelect:()=>void create("personal")}]}/></div><Button variant="ghost" size="sm" onClick={onConnectAgent}>Connect your agent</Button></div>;
  if(historyOpen&&active)return <ListPanel title="Chief" actions={actions}>
    {catalog.map(item=><ListRow key={item.id} icon={<MessageCircle size={20}/>} title={item.title||`Chief conversation ${item.id.slice(0,8)}`} subtitle={[scopeLabel(item.scope),item.createdAt?new Date(item.createdAt).toLocaleString():undefined].filter(Boolean).join(" · ")} onClick={()=>select(item.id)}/>)}
    {!catalog.length&&<p>No conversations.</p>}{error&&<p role="alert">{error}</p>}
  </ListPanel>;
  return <PageContent width="conversation" className="system-conversation" hidden={!active} aria-label="Chief conversation">
    <PanelContentHeader title="Chief" titleAccessory={scopeLabel(selected?.scope)&&<span className="text-sm text-muted-foreground">{scopeLabel(selected?.scope)}</span>} actions={actions}/>
    <ConnectionRequests key={conversationId||"new"} conversationId={conversationId||undefined} active={active&&!historyOpen}/>
    <div className="system-messages" ref={container} role="log" aria-label="Conversation" aria-live="polite" aria-busy={responding} onScroll={event=>{const target=event.currentTarget;followLatest.current=target.scrollHeight-target.scrollTop-target.clientHeight<64;}}>
      {messages.length===0&&!outbox&&<p className="system-empty">What’s on your mind?</p>}
      {messages.map((message,index)=><MessageBubble key={message.id||index} author={message.role==="user"?"You":message.author||"Chief"} outgoing={message.role==="user"} assistant={message.role==="assistant"} metadata={message.role==="assistant"&&message.model?[message.model.provider,message.model.modelId].filter(Boolean).join(" · "):undefined}>{message.text||message.content}</MessageBubble>)}
      {outbox&&<MessageBubble author="You" outgoing>{outbox.text}</MessageBubble>}
      {responding&&(pending||responseStage)&&<div role="status" className="text-sm text-muted-foreground">{pending?'Working on it...':responseStage}</div>}
      <IntelligenceInbox orgId={orgId} conversationId={conversationId||undefined} decisions={intelligence.decisions} inputs={intelligence.inputs} automation={intelligence.automation} onReplied={intelligence.refresh}/>
      {intelligence.error&&<p role="alert">{intelligence.error}</p>}
    </div>
    <ChatComposer sticky label="Message Chief" value={draft} error={error||deliveryError} disabled={pending||(!conversationId&&!creationRecovery)||(sessionEnded&&!recoveryScope)} submitDisabled={responding} submitLabel={responding?"Waiting for Chief":pendingOperation(`chief-message:${conversationId}`)?"Retry message":"Send message"} textareaProps={{id:"system-message",placeholder:"Message Chief…",readOnly:!!pendingOperation(`chief-message:${conversationId}`),onChange:event=>setDraft(event.target.value)}} recoveryAction={recoveryAction} onSubmit={()=>void send()}/>
  </PageContent>;
}
