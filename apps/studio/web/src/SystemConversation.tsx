import { agentStreamStart, type AgentStreamCursor, projectAgentConversation, appendAgentEvent, mergeAgentHistory, pendingMessage, receivedPendingMessage, AGENT_WORKING_LABEL, STOPPED_TURN, observeChiefResponse, chiefResponsePresentation, type ChiefResponseContact, type PendingMessage } from "./agent-events";
import { agentDeliveryError, agentResponseError } from "./agent-delivery.mjs";
import { ApiError,apiSession,consumeNdjson,isTransientError,post,request } from "./api";
import { Fragment,useEffect,useRef,useState } from "react";
import { History,Plus,MessageCircle,Bot } from "lucide-react";
import { ChatComposer } from "./components/ChatComposer";
import { MessageBubble } from "./components/MessageBubble";
import { ChatTimestamp } from "./components/ChatTimestamp";
import { Panel, ReorderablePanels } from "./components/ReorderablePanels";
import { PageContent } from "./components/PageContent";
import { MarkdownView } from "./MarkdownView";
import { CHIEF_MESSAGE_LIMIT_BYTES, withinTextLimit } from "./text-limit.mjs";
import { isNearBottom } from "./scroll-pin.mjs";
import { singleFlight } from "./single-flight.mjs";
import { PageHeader } from "./components/PageHeader";
import { PanelActions } from "./components/PanelActions";
import { ListPanel } from "./components/ListPanel";
import { EmptyList } from "./components/EmptyList";
import { ListRow } from "./components/ListRow";
import { useLocalDraft } from "./components/useLocalDraft";
import { durableAction,pendingOperation,useIntelligence } from "./agent-intelligence";
import { IntelligenceInbox } from "./IntelligenceInbox";
import { ConnectionRequests } from "./outbound/ConnectionRequests";
import { failedReadOutcome, isAccessRefusal, userMessage } from "./api-errors.mjs";
import { ThreadActivityIndicator } from "./components/ThreadActivityIndicator";
import { FailedTurn } from "./components/FailedTurn";
import { Button } from "./components/ui/button";
import type { ThreadActivityStatus } from "./useThreadActivityStatus";
import type { ThreadSummary } from "./thread-shapes";
import { THREAD_ACTIVITY_FRESHNESS_MS } from "./thread-activity.mjs";

type ConversationScope="personal";
type Admission={operationId:string;deliveryId:string;text:string;state:string;result?:{code?:string;error?:string;agentSessionId?:string}};
type Conversation={id:string;orgId?:string;projectId?:string|null;scope?:ConversationScope;agentSessionId?:string|null;title?:string;createdAt?:string;events?:any[];streamCursor?:AgentStreamCursor;pendingMessages?:Admission[]};
export function SystemConversation({active,orgId,projectId,threads,getThreadActivity,onThreadReferencesChange,onOpenThread,onConnectAgent}:{active:boolean;orgId:string;projectId:string;threads:ThreadSummary[];getThreadActivity:(id:string)=>ThreadActivityStatus;onThreadReferencesChange:(hasReferences:boolean)=>void;onOpenThread:(id:string)=>void;onConnectAgent:()=>void}) {
  // Chief sessions belong to a project: each runs in that project's workspace with its files.
  const storageKey=`studio:${apiSession()?.user.id}:${orgId}:${projectId}:chief`;
  const [conversationId,setConversationId]=useState<string|null>(()=>{try{return sessionStorage.getItem(storageKey)||null;}catch{return null;}});
  const [catalog,setCatalog]=useState<Conversation[]>([]);
  // History's empty state describes a list that loaded; a failed load shows its error instead.
  const [catalogLoaded,setCatalogLoaded]=useState(false);const [catalogError,setCatalogError]=useState("");
  const [historyOpen,setHistoryOpen]=useState(false);
  const [projection,setProjection]=useState(()=>projectAgentConversation([]));
  const {messages,threadAnchors,orphanThreadAnchors}=projection;
  const hasThreadReferences=threadAnchors.size>0||orphanThreadAnchors.size>0;
  const [draft,setDraft,clearDraft,copyDraftTo]=useLocalDraft([orgId,"chief",conversationId||"new","composer"]);
  const [pending,setPending]=useState(false);
  const [responding,setResponding]=useState(false);
  const ownResponse=useRef(observeChiefResponse([]));
  const ownContact=useRef<ChiefResponseContact>({down:true,receivedAt:null,accessStatus:null});
  const [,setOwnRevision]=useState(0);
  const ownExpiry=useRef<number|null>(null);
  const [outbox,setOutbox]=useState<PendingMessage|null>(null);
  const [admissions,setAdmissions]=useState<Admission[]>([]);
  const [sessionEnded,setSessionEnded]=useState(false);
  // `error` is the composer's own: a send's refusal or uncertain outcome, its size, an ended session.
  // A refused read is `accessError`, a failed turn `turnError` or `deliveryError`, and an awaited
  // reply whose reads stopped `stalled` (with the control that restarts them), all shown in the
  // conversation; `loadError` and `catalogError` show there only when the conversation shows nothing else.
  const [error,setError]=useState("");const [loadError,setLoadError]=useState("");const [deliveryError,setDeliveryError]=useState("");
  const [accessError,setAccessError]=useState("");const [turnError,setTurnError]=useState("");const [stalled,setStalled]=useState("");
  const container=useRef<HTMLDivElement>(null);const stream=useRef<AbortController|null>(null);
  const delivery=useRef<AbortController|null>(null);
  const events=useRef<any[]>([]);
  const streamCursor=useRef<AgentStreamCursor|null>(null);
  const awaitingDelivery=useRef<PendingMessage|undefined>(undefined);
  const followLatest=useRef(true);
  const generation=useRef(0);
  const viewingConversation=useRef(false);
  viewingConversation.current=active&&!historyOpen;
  const [connectionRevision,setConnectionRevision]=useState(0);
  const intelligence=useIntelligence(orgId,undefined,conversationId||undefined,{
    active:active&&!historyOpen&&!!conversationId,poll:false,
  });
  const refreshConnections=()=>setConnectionRevision(value=>value+1);
  function refreshPanels(){intelligence.refresh();refreshConnections();}
  function refreshOwnPresentation():void {
    if(ownExpiry.current!==null){window.clearTimeout(ownExpiry.current);ownExpiry.current=null;}
    const contact=ownContact.current;
    const status=chiefResponsePresentation(ownResponse.current,contact,Date.now());
    if(contact.down&&contact.accessStatus===null&&status.working&&contact.receivedAt!==null){
      const remaining=contact.receivedAt+THREAD_ACTIVITY_FRESHNESS_MS-Date.now();
      if(remaining>0)ownExpiry.current=window.setTimeout(()=>{ownExpiry.current=null;setOwnRevision(value=>value+1);},remaining);
    }
    setOwnRevision(value=>value+1);
  }
  function updateOwnContact(change:Partial<ChiefResponseContact>):void {
    ownContact.current={...ownContact.current,...change};refreshOwnPresentation();
  }
  function denyOwnResponse(cause:unknown):boolean {
    if(!isAccessRefusal(cause))return false;
    updateOwnContact({accessStatus:cause.status,down:true});setResponding(false);return true;
  }
  /** A refused read of this conversation: the refusal replaces the wait, in the conversation. */
  function refused(cause:unknown):boolean {
    if(!denyOwnResponse(cause))return false;
    setAccessError(userMessage(cause));return true;
  }
  /** A failed read of the conversation, by the house rule: a refusal replaces the content; a reply
   * still awaited is never left on reads that stopped (`stoppedFollowing`); with nothing on screen
   * the reason shows in place; over the conversation with nothing awaited, nothing more is said. */
  function failedObservation(cause:unknown){
    if(refused(cause))return;
    if(ownResponseWaiting()){stoppedFollowing(cause);return;}
    if(failedReadOutcome(cause,{shown:events.current.length>0||!!awaitingDelivery.current,started:false})==="in-place")setLoadError(userMessage(cause));
  }
  /** The reads that follow an awaited reply stopped (a failure that is not retried, or the
   * give-up): say so in the conversation beside the control that restarts them, and release Send
   * as a failed status read always has. */
  function stoppedFollowing(cause:unknown){
    setStalled(userMessage(cause));awaitingDelivery.current=undefined;setResponding(false);
  }
  /** The window-focus and online recovery of the open conversation; the stalled line's control runs it too. */
  const resumeReads=useRef(()=>{});
  const ownStatus=chiefResponsePresentation(ownResponse.current,ownContact.current,Date.now());
  function ownResponseWaiting():boolean {
    const waitingForDelivery=!!awaitingDelivery.current&&!receivedPendingMessage(events.current,awaitingDelivery.current);
    if(waitingForDelivery)return true;
    if(ownContact.current.accessStatus!==null)return false;
    const lifecycle=ownResponse.current.sessionId?ownResponse.current.sessions.get(ownResponse.current.sessionId):undefined;
    const hasActiveTurn=!!lifecycle&&!lifecycle.terminal&&lifecycle.active.size>0;
    return hasActiveTurn;
  }
  function publish(next:any[],runtimeEvent?:Parameters<typeof observeChiefResponse>[0][number]){
    const changed=next!==events.current;events.current=next;
    if(changed){
      const projected=projectAgentConversation(next);
      setProjection(projected);
      onThreadReferencesChange(!historyOpen&&(projected.threadAnchors.size>0||projected.orphanThreadAnchors.size>0));
    }else if(!next.length)onThreadReferencesChange(false);
    setOutbox(current=>current&&receivedPendingMessage(next,current)?null:current);
    setAdmissions(current=>current.filter(item=>!receivedPendingMessage(next,{...item,seen:[]})));
    if(runtimeEvent)ownResponse.current=observeChiefResponse([runtimeEvent],ownResponse.current);
    if(runtimeEvent?.type==="turn.started")setTurnError("");
    refreshOwnPresentation();
    const waiting=ownResponseWaiting();
    setResponding(waiting);if(!waiting)awaitingDelivery.current=undefined;
    setDeliveryError(agentDeliveryError(next,apiSession()?.user.id)||(waiting?"":agentResponseError(next)));
  }
  async function readSnapshot(id:string,signal:AbortSignal){
    const current=generation.current;
    const conversation=await request<Conversation>(`/api/v1/conversations/${id}`,{signal});
    if(signal.aborted||generation.current!==current)return;
    ownResponse.current=observeChiefResponse(conversation.events||[],ownResponse.current,conversation.agentSessionId??null);
    updateOwnContact({receivedAt:Date.now(),accessStatus:null});setAccessError("");setStalled("");
    const cursor=conversation.streamCursor;
    if(cursor&&(streamCursor.current?.sessionId!==cursor.sessionId||cursor.nextIndex>streamCursor.current.nextIndex))streamCursor.current=cursor;
    const merged=mergeAgentHistory(events.current,conversation.events||[]);
    const queued=(conversation.pendingMessages||[]).filter(item=>!receivedPendingMessage(merged,{...item,seen:[]}));
    setAdmissions(queued);
    const waiting=queued.filter(item=>item.state!=="rejected"&&item.result?.code!=="workspace_start_failed").at(-1);
    if(waiting&&!awaitingDelivery.current)awaitingDelivery.current={...waiting,seen:[]};
    publish(merged);
    setLoadError("");
    return conversation;
  }
  async function observeAccepted(targetId:string,operationId:string,controller:AbortController,current:number,startFailed=false){
    const isCurrent=()=>!controller.signal.aborted&&generation.current===current&&stream.current===controller;
    let failures=0;
    try{
      while(isCurrent()){
        // Failed starts can recover server-side. Observe slowly without reopening the old session.
        if(startFailed){
          await new Promise<void>(resolve=>window.setTimeout(resolve,5000));
          if(!isCurrent())return;
        }
        let status:{state:string;deliveryId?:string;result?:Admission["result"]};
        try{
          status=await request(`/api/v1/conversations/${targetId}/messages/${encodeURIComponent(operationId)}?wait=true`,{signal:controller.signal});
          failures=0;
        }catch(cause){
          if(!isCurrent())return;
          if(!isTransientError(cause))throw cause;
          failures++;
          // Silent: "Reconnecting to Studio…" says it while the status read retries.
          await new Promise<void>(resolve=>window.setTimeout(resolve,Math.min(failures,5)*1000));
          continue;
        }
        if(!isCurrent())return;
        if(status.state==="rejected"||status.result?.code==="workspace_start_failed"){
          setAdmissions(items=>items.map(item=>item.operationId===operationId?{...item,state:status.state,result:status.result}:item));
          setOutbox(null);awaitingDelivery.current=undefined;setResponding(false);
          if(status.state==="rejected")return;
          startFailed=true;
          continue;
        }
        startFailed=false;
        setAdmissions(items=>items.map(item=>item.operationId===operationId?{...item,state:status.state,result:status.result}:item));
        if(status.state==="complete"){
          if(status.deliveryId){
            if(awaitingDelivery.current)awaitingDelivery.current={...awaitingDelivery.current,deliveryId:status.deliveryId};
            setOutbox(item=>item?{...item,deliveryId:status.deliveryId}:item);
            setAdmissions(items=>items.map(item=>item.operationId===operationId?{...item,deliveryId:status.deliveryId!}:item));
            publish(events.current);
          }
          await observe(targetId,status.result?.agentSessionId,controller,current);
          return;
        }
      }
    }catch(cause){if(isCurrent()&&(cause as Error).name!=="AbortError"){
      failedObservation(cause);awaitingDelivery.current=undefined;setResponding(false);
    }}
    finally{if(stream.current===controller){stream.current=null;controller.abort();}}
  }
  async function observe(targetId:string,sessionId:string|undefined,controller:AbortController,current:number){
    const isCurrent=()=>!controller.signal.aborted&&generation.current===current&&stream.current===controller;
    let retries=0;
    let readinessAttempts=0;
    let lastFailure:unknown;
    let quietLeases=0;
    try{
      while(isCurrent()){
        let leaseEnded=false;
        let interrupted=false;
        let opened=false;
        const firstIndex=agentStreamStart(streamCursor.current,sessionId);
        let nextIndex=firstIndex;
        const query=new URLSearchParams({startIndex:String(nextIndex)});
        if(sessionId)query.set("sessionId",sessionId);
        try{
          await consumeNdjson(`/api/v1/conversations/${targetId}/stream?${query}`,event=>{
            if(!isCurrent())return;
            if(event.$eve){
              leaseEnded=event.$eve==="stream.lease-ended";
              return;
            }
            readinessAttempts=0;
            nextIndex++;
            if(sessionId)streamCursor.current={sessionId,nextIndex};
            const next=appendAgentEvent(events.current,event);
            if(next===events.current)return;
            if(retries)retries=0;
            publish(next,event);
            if(event.type==="input.requested"||event.type==="input.resolved")intelligence.refresh();
            let authorization=event;
            while(authorization?.type==="subagent.event")authorization=authorization.data?.event;
            if(authorization?.type==="authorization.required"||authorization?.type==="authorization.completed")refreshConnections();
            // The harness writes this line, so its text is never shown: only the fixed line.
            if(event.error)setTurnError(STOPPED_TURN);
          },controller.signal,()=>{
            if(!isCurrent())return;
            if(!opened){opened=true;ownResponse.current=observeChiefResponse([],ownResponse.current,sessionId);}
            updateOwnContact({down:false,receivedAt:Date.now(),accessStatus:null});setAccessError("");setStalled("");
          });
        }catch(cause){
          if(!isCurrent())return;
          updateOwnContact({down:true});
          if(cause instanceof ApiError&&cause.code==="workspace_starting"){
            await new Promise<void>(resolve=>window.setTimeout(resolve,500));
            continue;
          }
          if(cause instanceof ApiError&&cause.status===503&&cause.code==="agent_session_starting"){
            readinessAttempts++;
            await new Promise<void>(resolve=>window.setTimeout(resolve,Math.min(readinessAttempts,5)*1000));
            continue;
          }
          interrupted=isTransientError(cause)||cause instanceof TypeError;lastFailure=cause;
          // A failure that is not a refusal is silent: the snapshot below and "Reconnecting to Studio…" carry on.
          if(refused(cause))return;
        }
        if(isCurrent())updateOwnContact({down:true});
        if(!isCurrent())return;
        if(leaseEnded){
          // A lease that carried nothing while the person's own message is still unreceived: after
          // two, Chief is not picking it up, so the reads stop as on a give-up.
          const unreceived=!!awaitingDelivery.current&&!receivedPendingMessage(events.current,awaitingDelivery.current);
          quietLeases=nextIndex===firstIndex&&unreceived?quietLeases+1:0;
          if(quietLeases>=2){stoppedFollowing(undefined);return;}
          // Renewal uses the stream cursor. A normal lease expiry needs no snapshot or panel reads.
          if(document.hidden&&!ownResponseWaiting())return;
          continue;
        }
        const before=events.current;
        const latest=await readSnapshot(targetId,controller.signal);
        if(!isCurrent()||!latest)return;
        if(events.current!==before)refreshPanels();
        const waiting=ownResponseWaiting();
        const nextSession=latest.agentSessionId;
        // A reply still awaited after the last retry, or with no session left to follow: the reads
        // stop, and the screen says so.
        if(waiting&&(retries>=3||!nextSession)){stoppedFollowing(lastFailure);return;}
        if(!nextSession||retries>=3)return;
        if(!waiting&&nextSession===sessionId&&(!interrupted||retries>0))return;
        sessionId=nextSession;
        retries++;
        await new Promise<void>(resolve=>window.setTimeout(resolve,1000*retries));
      }
    }catch(cause){
      if(isCurrent())failedObservation(cause);
    }finally{
      if(stream.current===controller){updateOwnContact({down:true});stream.current=null;controller.abort();}
    }
  }
  function select(id:string|null){stream.current?.abort();delivery.current=null;generation.current++;ownResponse.current=observeChiefResponse([]);updateOwnContact({down:true,receivedAt:null,accessStatus:null});onThreadReferencesChange(false);setPending(false);setResponding(false);setOutbox(null);setAdmissions([]);awaitingDelivery.current=undefined;followLatest.current=true;setProjection(projectAgentConversation([]));events.current=[];streamCursor.current=null;setError("");setCatalogError("");setLoadError("");setDeliveryError("");setAccessError("");setTurnError("");setStalled("");setSessionEnded(false);setConversationId(id);setHistoryOpen(false);try{sessionStorage.setItem(storageKey,id||"");}catch{}}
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
    }catch(cause){if(!disposed&&generation.current===current){denyOwnResponse(cause);setCatalogError(userMessage(cause));}}}
    void load();return()=>{disposed=true;};
  },[active,orgId,historyOpen]);
  useEffect(()=>{
    if(!active||!conversationId||historyOpen)return;const abort=new AbortController();
    const identity=pendingOperation<{text:string}>(`chief-message:${conversationId}`);if(identity)setDraft(identity.value.text);
    const load=singleFlight(async()=>{
      if(delivery.current||stream.current&&!stream.current.signal.aborted)return;
      const current=generation.current;
      try{
        const conversation=await readSnapshot(conversationId,abort.signal);
        if(conversation&&!delivery.current&&(!stream.current||stream.current.signal.aborted)){
          const queued=conversation.pendingMessages?.filter(item=>item.state!=="rejected").at(-1);
          const startFailed=conversation.pendingMessages?.some(item=>item.result?.code==="workspace_start_failed");
          if(queued||conversation.agentSessionId&&!startFailed){
            const controller=new AbortController();stream.current=controller;
            if(queued)void observeAccepted(conversationId,queued.operationId,controller,generation.current,queued.result?.code==="workspace_start_failed");
            else void observe(conversationId,conversation.agentSessionId??undefined,controller,generation.current);
          }
        }
      }catch(cause){
        if(!abort.signal.aborted&&generation.current===current)failedObservation(cause);
      }
    });
    const resume=()=>{
      if(document.hidden)return;
      refreshPanels();
      void load();
    };
    resumeReads.current=resume;
    void load();
    window.addEventListener("focus",resume);
    window.addEventListener("online",resume);
    return()=>{
      abort.abort();stream.current?.abort();
      if(ownExpiry.current!==null){window.clearTimeout(ownExpiry.current);ownExpiry.current=null;}
      window.removeEventListener("focus",resume);
      window.removeEventListener("online",resume);
    };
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
    setPending(true);setResponding(true);followLatest.current=true;setError("");setDeliveryError("");setTurnError("");setStalled("");
    const current=++generation.current;stream.current?.abort();const controller=new AbortController();stream.current=controller;delivery.current=controller;
    const ownsDelivery=()=>generation.current===current&&delivery.current===controller;
    const isCurrent=()=>!controller.signal.aborted&&ownsDelivery();
    let observing=false;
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
        const waiting={...pendingMessage(events.current,operation.value.text),deliveryId:`${apiSession()?.user.id}:${operation.operationId}`};
        awaitingDelivery.current=waiting;setOutbox(waiting);
        return request(`/api/v1/conversations/${targetId}/messages`,{method:"POST",headers:{Prefer:"respond-async"},body:JSON.stringify({...operation.value,operationId:operation.operationId})});
      });
      if(!ownsDelivery())return;
      if(!receipt.state&&awaitingDelivery.current){const legacy={...awaitingDelivery.current,deliveryId:undefined};awaitingDelivery.current=legacy;setOutbox(legacy);}
      if(receipt.state&&awaitingDelivery.current){
        const admitted={...awaitingDelivery.current,deliveryId:receipt.deliveryId||awaitingDelivery.current.deliveryId!,operationId:receipt.operationId,state:receipt.state,result:receipt.result};
        awaitingDelivery.current=admitted;setOutbox(admitted);
        setAdmissions(items=>[...items.filter(item=>item.operationId!==admitted.operationId),admitted]);
        if(receipt.state==="complete")publish(events.current);
      }
      clearDraft();if(created)remember(created);
      // Delivery is complete; observing future events may never reach EOF.
      if(viewingConversation.current){
        const observer=controller.signal.aborted?new AbortController():controller;
        stream.current=observer;observing=true;
        if(receipt.state&&receipt.state!=="complete")void observeAccepted(targetId,receipt.operationId,observer,current);
        else void observe(targetId,receipt.state==="complete"?receipt.result?.agentSessionId:receipt.agentSessionId,observer,current);
      }
    }catch(cause){if(isCurrent()&&(cause as Error).name!=="AbortError"){
      if(created){copyDraftTo([orgId,"chief",created.id,"composer"]);clearDraft();remember(created);}
      setError(userMessage(cause));
      awaitingDelivery.current=undefined;setOutbox(null);if(!denyOwnResponse(cause))setResponding(ownResponseWaiting());
      setSessionEnded(cause instanceof ApiError&&cause.status===410&&cause.code==="agent_session_ended");
    }}
    finally{
      if(ownsDelivery()){
        delivery.current=null;setPending(false);
        if(!observing&&stream.current===controller)stream.current=null;
      }
    }
  }
  function recover(){startNew(true);}
  const recoveryAction=sessionEnded?{label:"Start new conversation",onSelect:recover}:undefined;
  const titleActions=<PanelActions size="icon" muted ariaLabel="Chief tools" items={[
    {label:"Conversation history",icon:History,active:historyOpen,onClick:()=>{onThreadReferencesChange(historyOpen&&hasThreadReferences);setHistoryOpen(value=>!value);}},
    {label:"Connect your agent",icon:Bot,onClick:onConnectAgent},
  ]}/>;
  const actions=<PanelActions size="icon" ariaLabel="Chief conversations" items={[
    {label:"New conversation",icon:Plus,disabled:pending,onClick:()=>startNew()},
  ]}/>;
  // projectAgentConversation already deduplicates each turn's references; a child created again in a later turn shows there too.
  function threadReferences(ids:string[]|undefined){
    return ids?.map(id=><div key={id} data-chief-thread-reference={id} className="flex items-center gap-2 text-sm">
      <a className="underline underline-offset-4" href={`#${new URLSearchParams({thread:id})}`} onClick={event=>{if(event.button===0&&!event.metaKey&&!event.ctrlKey&&!event.shiftKey&&!event.altKey){event.preventDefault();onOpenThread(id);}}}>{threads.find(thread=>thread.id===id)?.title||"Open thread"}</a>
      <ThreadActivityIndicator {...getThreadActivity(id)} surface="chief"/>
    </div>);
  }
  if(historyOpen&&active)return <ListPanel title="Chief" titleAccessory={titleActions} actions={actions}>
    {catalog.map(item=><ListRow key={item.id} icon={<MessageCircle size={20}/>} title={item.title||`Chief conversation ${item.id.slice(0,8)}`} subtitle={item.createdAt?new Date(item.createdAt).toLocaleString():undefined} onClick={()=>select(item.id)}/>)}
    {catalogError
      ? catalog.length ? <p role="alert">{catalogError}</p> : <EmptyList role="alert" message={catalogError}/>
      : catalogLoaded&&!catalog.length&&<EmptyList message="No conversations." action={{label:"New conversation",disabled:pending,onClick:()=>startNew()}}/>}
  </ListPanel>;
  const empty=messages.length===0&&!hasThreadReferences&&!outbox&&!admissions.length;
  return <ReorderablePanels scope="chief-panes" className="workspace-panes" hidden={!active}>
    <Panel id="chat" label="Chief" contentWidth="wide" surface="page">
      <PageContent width="conversation" className="conversation-header shrink-0">
        <PageHeader title="Chief" titleAccessory={titleActions} actions={actions}/>
        <ConnectionRequests key={conversationId||"new"} conversationId={conversationId||undefined} active={active&&!historyOpen} revision={connectionRevision} onRevoked={refreshConnections}/>
      </PageContent>
      <section className="conversation data-empty:justify-center data-empty:pb-16 [&[data-empty]>.messages]:flex-none" aria-label="Chief conversation" data-empty={empty||undefined}>
        <div className="messages" ref={container} role="log" aria-label="Conversation" aria-live="polite" aria-busy={responding} onScroll={event=>{followLatest.current=isNearBottom(event.currentTarget);}}><PageContent width="conversation">
          {empty&&!accessError&&((loadError||catalogError)?<p role="alert">{loadError||catalogError}</p>:<p className="m-0 text-center text-muted-foreground">What’s on your mind?</p>)}
          {threadReferences(orphanThreadAnchors.get(null))}
          {messages.map((message,index)=><Fragment key={message.id||index}><ChatTimestamp at={message.at} previousAt={index?messages[index-1].at??null:undefined}/><MessageBubble author={message.role==="user"?"You":message.author||"Chief"} outgoing={message.role==="user"} assistant={message.role==="assistant"}>{message.role==="assistant"?<><MarkdownView compact frontmatter={false} content={message.text}/>{threadReferences(threadAnchors.get(message.id))}</>:message.text}</MessageBubble>{threadReferences(orphanThreadAnchors.get(message.id))}</Fragment>)}
          {(outbox||admissions.length>0)&&<ChatTimestamp at={new Date().toISOString()} previousAt={messages.length?messages.at(-1)!.at??null:undefined}/>}
          {admissions.filter(item=>item.deliveryId!==outbox?.deliveryId).map(item=><MessageBubble key={item.operationId} author="You" outgoing><span>{item.text}</span>{item.result?.code==="workspace_start_failed"?<p role="alert">{item.state==="pending"?"Your message is saved but was not delivered.":"Your message is saved, but delivery is not confirmed."} {item.result.error}</p>:item.result?.code==="workspace_waiting"&&item.state==="pending"?<p role="status">Your message is saved. {item.result.error}</p>:item.state==="rejected"&&<p role="alert">{item.result?.error||"The message could not be delivered."}</p>}</MessageBubble>)}
          {outbox&&<MessageBubble author="You" outgoing>{outbox.text}</MessageBubble>}
          <FailedTurn message={turnError||deliveryError}/>
          {accessError&&<p role="alert">{accessError}</p>}
          {stalled&&<div className="flex flex-wrap items-center gap-3 [&_p]:m-0"><p role="alert">Studio stopped checking for Chief’s reply. {stalled}</p><Button type="button" variant="secondary" size="sm" onClick={()=>{document.getElementById("system-message")?.focus();resumeReads.current();}}>Check again</Button></div>}
          {ownStatus.working&&<ThreadActivityIndicator surface="chief-response" animate label={ownStatus.label} labelVisibility={ownStatus.label===AGENT_WORKING_LABEL?"sr-only":"visible"}/>}
          {ownStatus.reconnecting&&!stalled&&<ThreadActivityIndicator surface="chief-response" animate={false} label="Reconnecting to Studio…"/>}
          <IntelligenceInbox conversationId={conversationId||undefined} inputs={intelligence.inputs} onReplied={intelligence.refresh}/>
          {intelligence.error&&<p role="alert">{intelligence.error}</p>}
        </PageContent></div>
        <PageContent width="conversation" className="conversation-composer shrink-0"><ChatComposer label="Message Chief" liftToasts={!empty} value={draft} error={error} disabled={pending} submitDisabled={responding} submitLabel={responding?"Waiting for Chief":pendingOperation(`chief-message:${conversationId}`)?"Retry message":"Send message"} textareaProps={{id:"system-message",placeholder:"Message Chief…",maxLength:CHIEF_MESSAGE_LIMIT_BYTES,readOnly:!!pendingOperation(`chief-message:${conversationId}`),onChange:event=>setDraft(event.target.value)}} recoveryAction={recoveryAction} onSubmit={()=>void send()}/></PageContent>
      </section>
    </Panel>
  </ReorderablePanels>;
}
