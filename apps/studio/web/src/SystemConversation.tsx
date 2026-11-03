import { agentMessages } from "./agent-events";
import { agentDeliveryError } from "./agent-delivery.mjs";
import { isNearBottom } from "./scroll-pin.mjs";
import { ApiError,apiSession,consumeNdjson,post,request } from "./api";
import { useEffect,useRef,useState } from "react";
import { History,Plus,MessageCircle,Users,Lock,Plug } from "lucide-react";
import { ChatComposer } from "./components/ChatComposer";
import { MarkdownView } from "./MarkdownView";
import { CHIEF_MESSAGE_LIMIT_BYTES, withinTextLimit } from "./text-limit.mjs";
import { MessageBubble } from "./components/MessageBubble";
import { PageHeader } from "./components/PageHeader";
import { Panel,ReorderablePanels } from "./components/ReorderablePanels";
import { PanelActions } from "./components/PanelActions";
import { PanelActionMenu } from "./components/PanelActionMenu";
import { ListPanel } from "./components/ListPanel";
import { ListRow } from "./components/ListRow";
import { useLocalDraft } from "./components/useLocalDraft";
import { Button } from "./components/ui/button";
import { durableAction,pendingOperation,useIntelligence } from "./agent-intelligence";
import { IntelligenceInbox } from "./IntelligenceInbox";
import { ConnectionRequests } from "./outbound/ConnectionRequests";

type ConversationScope="organization"|"personal";
type Conversation={id:string;orgId?:string;scope?:ConversationScope;agentSessionId?:string;title?:string;createdAt?:string;events?:any[]};
type Message={id?:string;role?:string;author?:string;text?:string;content?:string};
export function SystemConversation({active,orgId,onConnectAgent}:{active:boolean;orgId:string;threads:any[];onOpenThread:(id:string)=>void;onConnectAgent:()=>void}) {
  const storageKey=`studio:${apiSession()?.user.id}:${orgId}:chief`;
  const [conversationId,setConversationId]=useState<string|null>(()=>{try{return sessionStorage.getItem(storageKey);}catch{return null;}});
  const [catalog,setCatalog]=useState<Conversation[]>([]);
  const [historyOpen,setHistoryOpen]=useState(false);
  const [messages,setMessages]=useState<Message[]>([]);
  const [draft,setDraft,clearDraft,copyDraftTo]=useLocalDraft([orgId,"chief",conversationId||"new","composer"]);
  const [pending,setPending]=useState(false);
  const [sessionEnded,setSessionEnded]=useState(false);
  const [organizationCreationDenied,setOrganizationCreationDenied]=useState(false);
  const [error,setError]=useState("");const [loadError,setLoadError]=useState("");const [deliveryError,setDeliveryError]=useState("");
  const container=useRef<HTMLDivElement>(null);const stream=useRef<AbortController|null>(null);
  // Follow new messages only while the reader is at the bottom; polling must not pull them back down.
  const pinned=useRef(true);
  const cursor=useRef(0);const events=useRef<any[]>([]);
  const generation=useRef(0);
  const intelligence=useIntelligence(orgId,undefined,conversationId||undefined,active&&!historyOpen);
  function select(id:string){stream.current?.abort();generation.current++;pinned.current=true;setPending(false);setMessages([]);events.current=[];cursor.current=0;setError("");setLoadError("");setDeliveryError("");setSessionEnded(false);setOrganizationCreationDenied(false);setConversationId(id);setHistoryOpen(false);try{sessionStorage.setItem(storageKey,id);}catch{}}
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
    const load=async()=>{try{
      const conversation=await request(`/api/v1/conversations/${conversationId}`,{signal:abort.signal});
      if(!abort.signal.aborted){events.current=conversation.events||[];cursor.current=events.current.length;setMessages(transcript(conversation));setDeliveryError(agentDeliveryError(events.current,apiSession()?.user.id));setLoadError("");}
    }catch(cause){if(!abort.signal.aborted)setLoadError((cause as Error).message);}};
    void load();const timer=window.setInterval(()=>{if(!document.hidden)void load();},3000);
    return()=>{abort.abort();window.clearInterval(timer);stream.current?.abort();};
  },[active,conversationId,historyOpen]);
  // Stay at the bottom while pinned, whatever grows: new messages, the inbox, an error line or a resize.
  useEffect(()=>{
    const el=container.current;if(!active||!el)return;
    const stick=()=>{if(pinned.current)el.scrollTop=el.scrollHeight;};
    stick();const observer=new ResizeObserver(stick);observer.observe(el);for(const child of el.children)observer.observe(child);
    return()=>observer.disconnect();
  },[active,messages]);
  async function send(){
    if(!conversationId||pending||sessionEnded||!draft.trim())return;
    if(!withinTextLimit(draft,CHIEF_MESSAGE_LIMIT_BYTES)){setError("Keep the message to 32,000 bytes or fewer.");return;}
    pinned.current=true;setPending(true);setError("");setDeliveryError("");
    const current=generation.current;stream.current?.abort();const controller=new AbortController();stream.current=controller;
    const ownsDelivery=()=>generation.current===current&&stream.current===controller;
    const isCurrent=()=>!controller.signal.aborted&&ownsDelivery();
    async function observe(){
      try{
        await consumeNdjson(`/api/v1/conversations/${conversationId}/stream?startIndex=${cursor.current}`,event=>{
          if(!isCurrent()||event.$eve)return;
          if(!event.meta?.id||!events.current.some(value=>value.meta?.id===event.meta.id)){events.current=[...events.current,event];cursor.current=events.current.length;setMessages(agentMessages(events.current));setDeliveryError(agentDeliveryError(events.current,apiSession()?.user.id));}
          if(event.error)setError(typeof event.error==="string"?event.error:"Agent execution failed.");
        },controller.signal);
        if(isCurrent()){intelligence.refresh();const latest=await request(`/api/v1/conversations/${conversationId}`,{signal:controller.signal});if(isCurrent())setMessages(transcript(latest));}
      }catch(cause){if(isCurrent()&&(cause as Error).name!=="AbortError")setError((cause as Error).message);}
    }
    try{
      await durableAction(`chief-message:${conversationId}`,{text:draft},operation=>post(`/api/v1/conversations/${conversationId}/messages`,{...operation.value,operationId:operation.operationId}));
      if(!ownsDelivery())return;clearDraft();
      // Delivery is complete; observing future events may never reach EOF.
      if(isCurrent())void observe();
    }catch(cause){if(isCurrent()&&(cause as Error).name!=="AbortError"){
      setError((cause as Error).message);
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
  const actions=<><PanelActions ariaLabel="Chief conversations" items={[{label:"Conversation history",icon:History,active:historyOpen,onClick:()=>setHistoryOpen(value=>!value)}]}/><PanelActionMenu label="New conversation" icon={Plus} disabled={pending} items={[{label:"New organization conversation",icon:Users,onSelect:()=>void create("organization")},{label:"New personal conversation",icon:Lock,onSelect:()=>void create("personal")}]}/><Button variant="ghost" size="icon-sm" aria-label="Connect your agent" title="Connect your agent" onClick={onConnectAgent}><Plug size={17} aria-hidden="true"/></Button></>;
  if(historyOpen&&active)return <ListPanel title="Chief" actions={actions}>
    {catalog.map(item=><ListRow key={item.id} icon={<MessageCircle size={20}/>} title={item.title||`Chief conversation ${item.id.slice(0,8)}`} subtitle={[scopeLabel(item.scope),item.createdAt?new Date(item.createdAt).toLocaleString():undefined].filter(Boolean).join(" · ")} onClick={()=>select(item.id)}/>)}
    {!catalog.length&&<p>No conversations.</p>}{error&&<p role="alert">{error}</p>}
  </ListPanel>;
  // Chief is a thread-shaped conversation: the same single chat pane, header and composer as a thread.
  return <ReorderablePanels scope="chief-panes" className="workspace-panes" hidden={!active}>
    <Panel id="chat" label="Chief" contentWidth="conversation" surface="page">
      <PageHeader title="Chief" subtitle={scopeLabel(selected?.scope)} actions={actions}/>
      <ConnectionRequests key={conversationId||"new"} conversationId={conversationId||undefined} active={active&&!historyOpen}/>
      <section className="conversation" aria-label="Chief conversation" data-empty={messages.length===0||undefined}>
        <div className="messages" ref={container} role="log" aria-label="Conversation" aria-live="polite" onScroll={event=>{pinned.current=isNearBottom(event.currentTarget);}}>
          {messages.length===0&&<p className="conversation-empty">What’s on your mind?</p>}
          {messages.map((message,index)=><MessageBubble key={message.id||index} author={message.role==="user"?"You":message.author||"Chief"} outgoing={message.role==="user"} assistant={message.role==="assistant"}>{message.role==="assistant"?<MarkdownView compact frontmatter={false} content={message.text||message.content||""}/>:message.text||message.content}</MessageBubble>)}
          <IntelligenceInbox orgId={orgId} conversationId={conversationId||undefined} decisions={intelligence.decisions} inputs={intelligence.inputs} automation={intelligence.automation} onReplied={intelligence.refresh}/>
          {intelligence.error&&intelligence.error!==(error||loadError)&&<p role="alert">{intelligence.error}</p>}
        </div>
        <ChatComposer label="Message Chief" value={draft} error={error||loadError||deliveryError} disabled={pending||(!conversationId&&!creationRecovery)||(sessionEnded&&!recoveryScope)} submitLabel={pendingOperation(`chief-message:${conversationId}`)?"Retry message":"Send message"} textareaProps={{id:"system-message",placeholder:"Message Chief…",maxLength:CHIEF_MESSAGE_LIMIT_BYTES,readOnly:!!pendingOperation(`chief-message:${conversationId}`),onChange:event=>setDraft(event.target.value)}} recoveryAction={recoveryAction} onSubmit={()=>void send()}/>
      </section>
    </Panel>
  </ReorderablePanels>;
}
function transcript(conversation:any):Message[]{return Array.isArray(conversation.messages)?conversation.messages:agentMessages(conversation.events||[]);}
