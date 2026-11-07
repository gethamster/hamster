import { agentStreamStart, type AgentStreamCursor, agentMessages, appendAgentEvent, mergeAgentHistory, pendingMessage, receivedPendingMessage, agentResponsePending, agentResponseStage, type AgentModel, type PendingMessage } from "./agent-events";
import { agentDeliveryError, agentResponseError } from "./agent-delivery.mjs";
import { ApiError,apiSession,consumeNdjson,post,request } from "./api";
import { useEffect,useRef,useState } from "react";
import { History,Plus,MessageCircle,Bot } from "lucide-react";
import { ChatComposer } from "./components/ChatComposer";
import { MessageBubble } from "./components/MessageBubble";
import { Panel, ReorderablePanels } from "./components/ReorderablePanels";
import { PageContent } from "./components/PageContent";
import { MarkdownView } from "./MarkdownView";
import { CHIEF_MESSAGE_LIMIT_BYTES, withinTextLimit } from "./text-limit.mjs";
import { isNearBottom } from "./scroll-pin.mjs";
import { PageHeader } from "./components/PageHeader";
import { PanelActions } from "./components/PanelActions";
import { ListPanel } from "./components/ListPanel";
import { EmptyList } from "./components/EmptyList";
import { ListRow } from "./components/ListRow";
import { useLocalDraft } from "./components/useLocalDraft";
import { durableAction,pendingOperation,useIntelligence } from "./agent-intelligence";
import { IntelligenceInbox } from "./IntelligenceInbox";
import { ConnectionRequests } from "./outbound/ConnectionRequests";

type ConversationScope="personal";
type Conversation={id:string;orgId?:string;projectId?:string|null;scope?:ConversationScope;agentSessionId?:string;title?:string;createdAt?:string;events?:any[]};
type Message={id?:string;role?:string;author?:string;text?:string;content?:string;model?:AgentModel};
export function SystemConversation({active,orgId,projectId,onConnectAgent}:{active:boolean;orgId:string;projectId:string;threads:any[];onOpenThread:(id:string)=>void;onConnectAgent:()=>void}) {
  // Chief sessions belong to a project: each runs in that project's workspace with its files.
  const storageKey=`studio:${apiSession()?.user.id}:${orgId}:${projectId}:chief`;
  const [conversationId,setConversationId]=useState<string|null>(()=>{try{return sessionStorage.getItem(storageKey)||null;}catch{return null;}});
  const [catalog,setCatalog]=useState<Conversation[]>([]);
  // History's empty state describes a list that loaded; a failed load shows its error instead.
  const [catalogLoaded,setCatalogLoaded]=useState(false);const [catalogError,setCatalogError]=useState("");
  const [historyOpen,setHistoryOpen]=useState(false);
  const [messages,setMessages]=useState<Message[]>([]);
  const [draft,setDraft,clearDraft,copyDraftTo]=useLocalDraft([orgId,"chief",conversationId||"new","composer"]);
  const [pending,setPending]=useState(false);
  const [responding,setResponding]=useState(false);
  const [responseStage,setResponseStage]=useState('Working on it…');
  const [outbox,setOutbox]=useState<PendingMessage|null>(null);
  const [sessionEnded,setSessionEnded]=useState(false);
  const [error,setError]=useState("");const [loadError,setLoadError]=useState("");const [deliveryError,setDeliveryError]=useState("");
  const container=useRef<HTMLDivElement>(null);const stream=useRef<AbortController|null>(null);
  const delivery=useRef<AbortController|null>(null);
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
    setDeliveryError(agentDeliveryError(next,apiSession()?.user.id)||(waiting?"":agentResponseError(next)));
  }
  async function observe(targetId:string,sessionId:string|undefined,controller:AbortController,current:number){
    const isCurrent=()=>!controller.signal.aborted&&generation.current===current&&stream.current===controller;
    try{
      // Stored history paints first; resume live events at its session-bound cursor.
      let nextIndex=agentStreamStart(streamCursor.current,sessionId);
      const query=new URLSearchParams({startIndex:String(nextIndex)});
      if(sessionId)query.set('sessionId',sessionId);
      await consumeNdjson(`/api/v1/conversations/${targetId}/stream?${query}`,event=>{
        if(!isCurrent()||event.$eve)return;
        nextIndex++;
        if(sessionId&&(streamCursor.current?.sessionId!==sessionId||nextIndex>streamCursor.current.nextIndex))streamCursor.current={sessionId,nextIndex};
        publish(appendAgentEvent(events.current,event));
        if(event.error)setError(typeof event.error==="string"?event.error:"Agent execution failed.");
      },controller.signal);
      if(isCurrent()){
        intelligence.refresh();
        const latest=await request(`/api/v1/conversations/${targetId}`,{signal:controller.signal});
        if(isCurrent())publish(mergeAgentHistory(events.current,latest.events||[]));
      }
    }catch(cause){if(isCurrent()&&(cause as Error).name!=="AbortError")setError((cause as Error).message);}
    finally{if(stream.current===controller)stream.current=null;}
  }
  function select(id:string|null){stream.current?.abort();delivery.current=null;generation.current++;setPending(false);setResponding(false);setOutbox(null);awaitingDelivery.current=undefined;followLatest.current=true;setMessages([]);events.current=[];streamCursor.current=null;setError("");setCatalogError("");setLoadError("");setDeliveryError("");setSessionEnded(false);setConversationId(id);setHistoryOpen(false);try{sessionStorage.setItem(storageKey,id||"");}catch{}}
  function startNew(transferDraft=false){
    if(pending)return;
    if(transferDraft)copyDraftTo([orgId,"chief","new","composer"]);
    select(null);
  }
  function remember(conversation:Conversation){
    setCatalog(previous=>[conversation,...previous.filter(item=>item.id!==conversation.id)]);
    setConversationId(conversation.id);
    try{sessionStorage.setItem(storageKey,conversation.id);}catch{}
  }
  useEffect(()=>{
    if(!active||!orgId)return;let disposed=false;const current=generation.current;
    function loaded(next:Conversation[]){setCatalog(next);setCatalogLoaded(true);setCatalogError("");}
    async function load(){try{
      const rows=await request<Conversation[]>(`/api/v1/conversations?orgId=${encodeURIComponent(orgId)}&chief=true&projectId=${encodeURIComponent(projectId)}`);
      if(disposed||generation.current!==current)return;
      if(conversationId&&!rows.some(item=>item.id===conversationId)){
        try {
          const saved=await request<Conversation>(`/api/v1/conversations/${conversationId}`);
          if(disposed||generation.current!==current)return;
          if(saved.orgId===orgId&&saved.projectId===projectId&&saved.scope==="personal"){loaded([{id:saved.id,orgId:saved.orgId,projectId:saved.projectId,scope:saved.scope},...rows]);return;}
        } catch(cause){if(!(cause instanceof ApiError)||![403,404].includes(cause.status))throw cause;}
      }
      if(disposed||generation.current!==current)return;loaded(rows);
      let newSelected=false;try{newSelected=sessionStorage.getItem(storageKey)==="";}catch{}
      if((!conversationId&&!newSelected)||(conversationId&&!rows.some(item=>item.id===conversationId))){if(rows.length){select(rows[0].id);}else{select(null);}}
    }catch(cause){if(!disposed&&generation.current===current)setCatalogError((cause as Error).message);}}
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
        publish(mergeAgentHistory(events.current,conversation.events||[]));setLoadError("");
        if(conversation.agentSessionId&&!delivery.current&&(!stream.current||stream.current.signal.aborted)){
          const controller=new AbortController();stream.current=controller;
          void observe(conversationId,conversation.agentSessionId,controller,generation.current);
        }
      }
    }catch(cause){if(!abort.signal.aborted)setLoadError((cause as Error).message);}finally{loading=false;}};
    void load();const timer=window.setInterval(()=>{if(!document.hidden)void load();},3000);
    return()=>{abort.abort();window.clearInterval(timer);stream.current?.abort();};
  },[active,conversationId,historyOpen]);
  useEffect(()=>{
    const el=container.current;if(!active||!el)return;
    const stick=()=>{if(followLatest.current)el.scrollTop=el.scrollHeight;};
    stick();const observer=new ResizeObserver(stick);observer.observe(el);for(const child of el.children)observer.observe(child);
    return()=>observer.disconnect();
  },[active,messages,outbox,responding]);
  async function send(){
    if(pending||responding||sessionEnded||!draft.trim())return;
    if(!withinTextLimit(draft,CHIEF_MESSAGE_LIMIT_BYTES)){setError("Keep the message to 32,000 bytes or fewer.");return;}
    setPending(true);setResponding(true);followLatest.current=true;setError("");setDeliveryError("");
    const current=generation.current;stream.current?.abort();const controller=new AbortController();stream.current=controller;delivery.current=controller;
    const ownsDelivery=()=>generation.current===current&&delivery.current===controller;
    const isCurrent=()=>!controller.signal.aborted&&ownsDelivery();
    let targetId=conversationId;
    let created:Conversation|undefined;
    const waiting=pendingMessage(events.current,draft);
    awaitingDelivery.current=waiting;setOutbox(waiting);
    try{
      if(!targetId){
        const conversation:Conversation=await durableAction(`chief-create:${orgId}:${projectId}:personal`,{orgId,projectId,scope:"personal"},operation=>post<Conversation>("/api/v1/conversations",{...operation.value,operationId:operation.operationId}));
        if(!isCurrent())return;
        created=conversation;targetId=conversation.id;
      }
      const receipt=await durableAction(`chief-message:${targetId}`,{text:draft},operation=>{
        const waiting=pendingMessage(events.current,operation.value.text);
        awaitingDelivery.current=waiting;setOutbox(waiting);
        return post(`/api/v1/conversations/${targetId}/messages`,{...operation.value,operationId:operation.operationId});
      });
      if(!ownsDelivery())return;clearDraft();if(created)remember(created);setResponseStage(agentResponseStage(events.current,awaitingDelivery.current));
      // Delivery is complete; observing future events may never reach EOF.
      if(isCurrent())void observe(targetId,receipt.agentSessionId,controller,current);
    }catch(cause){if(isCurrent()&&(cause as Error).name!=="AbortError"){
      if(created){copyDraftTo([orgId,"chief",created.id,"composer"]);clearDraft();remember(created);}
      setError((cause as Error).message);
      awaitingDelivery.current=undefined;setOutbox(null);setResponding(agentResponsePending(events.current));
      setSessionEnded(cause instanceof ApiError&&cause.status===410&&cause.code==="agent_session_ended");
    }}
    finally{if(ownsDelivery()){delivery.current=null;setPending(false);}}
  }
  function recover(){startNew(true);}
  const recoveryAction=sessionEnded?{label:"Start new conversation",onSelect:recover}:undefined;
  const titleActions=<PanelActions size="icon" muted ariaLabel="Chief tools" items={[
    {label:"Conversation history",icon:History,active:historyOpen,onClick:()=>setHistoryOpen(value=>!value)},
    {label:"Connect your agent",icon:Bot,onClick:onConnectAgent},
  ]}/>;
  const actions=<PanelActions size="icon" ariaLabel="Chief conversations" items={[
    {label:"New conversation",icon:Plus,disabled:pending,onClick:()=>startNew()},
  ]}/>;
  if(historyOpen&&active)return <ListPanel title="Chief" titleAccessory={titleActions} actions={actions}>
    {catalog.map(item=><ListRow key={item.id} icon={<MessageCircle size={20}/>} title={item.title||`Chief conversation ${item.id.slice(0,8)}`} subtitle={item.createdAt?new Date(item.createdAt).toLocaleString():undefined} onClick={()=>select(item.id)}/>)}
    {catalogError
      ? catalog.length ? <p role="alert">{catalogError}</p> : <EmptyList role="alert" message={catalogError}/>
      : catalogLoaded&&!catalog.length&&<EmptyList message="No conversations." action={{label:"New conversation",disabled:pending,onClick:()=>startNew()}}/>}
  </ListPanel>;
  return <ReorderablePanels scope="chief-panes" className="workspace-panes" hidden={!active}>
    <Panel id="chat" label="Chief" contentWidth="wide" surface="page">
      <PageContent width="conversation" className="conversation-header">
        <PageHeader title="Chief" titleAccessory={titleActions} actions={actions}/>
        <ConnectionRequests key={conversationId||"new"} conversationId={conversationId||undefined} active={active&&!historyOpen}/>
      </PageContent>
      <section className="conversation" aria-label="Chief conversation" data-empty={messages.length===0&&!outbox||undefined}>
        <div className="messages" ref={container} role="log" aria-label="Conversation" aria-live="polite" aria-busy={responding} onScroll={event=>{followLatest.current=isNearBottom(event.currentTarget);}}><PageContent width="conversation">
          {messages.length===0&&!outbox&&<p className="conversation-empty">What’s on your mind?</p>}
          {messages.map((message,index)=><MessageBubble key={message.id||index} author={message.role==="user"?"You":message.author||"Chief"} outgoing={message.role==="user"} assistant={message.role==="assistant"}>{message.role==="assistant"?<MarkdownView compact frontmatter={false} content={message.text||message.content||""}/>:message.text||message.content}</MessageBubble>)}
          {outbox&&<MessageBubble author="You" outgoing>{outbox.text}</MessageBubble>}
          {responding&&(pending||responseStage)&&<div role="status" className="text-sm text-muted-foreground">{pending?'Working on it…':responseStage}</div>}
          <IntelligenceInbox conversationId={conversationId||undefined} inputs={intelligence.inputs} onReplied={intelligence.refresh}/>
          {intelligence.error&&intelligence.error!==(error||catalogError||loadError)&&<p role="alert">{intelligence.error}</p>}
        </PageContent></div>
        <PageContent width="conversation" className="conversation-composer"><ChatComposer label="Message Chief" value={draft} error={error||catalogError||loadError||deliveryError} disabled={pending} submitDisabled={responding} submitLabel={responding?"Waiting for Chief":pendingOperation(`chief-message:${conversationId}`)?"Retry message":"Send message"} textareaProps={{id:"system-message",placeholder:"Message Chief…",maxLength:CHIEF_MESSAGE_LIMIT_BYTES,readOnly:!!pendingOperation(`chief-message:${conversationId}`),onChange:event=>setDraft(event.target.value)}} recoveryAction={recoveryAction} onSubmit={()=>void send()}/></PageContent>
      </section>
    </Panel>
  </ReorderablePanels>;
}
