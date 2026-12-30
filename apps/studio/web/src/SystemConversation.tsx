import { agentStreamStart, type AgentStreamCursor, projectAgentConversation, appendAgentEvent, mergeAgentHistory, pendingMessage, receivedPendingMessage, AGENT_WORKING_LABEL, STOPPED_TURN, observeChiefResponse, chiefResponsePresentation, chiefResponseRunning, chiefTurnActive, type ChiefResponseContact, type PendingMessage, type EarlyCard, type PlacedCard, inlineCardView, movedInlineCards, earlyCardFits, earlyCardQuiet, chiefReplyCount } from "./agent-events";
import { agentDeliveryError, agentResponseError, latestTurnFailure } from "./agent-delivery.mjs";
import { ApiError,apiSession,consumeNdjson,isTransientError,post,request } from "./api";
import { Fragment,useCallback,useEffect,useRef,useState } from "react";
import { createPortal } from "react-dom";
import { useQueryClient } from "@tanstack/react-query";
import { Plus,Search,Square,X } from "lucide-react";
import { FirstRunGuide } from "./chief/FirstRunGuide";
import type { FirstRunStatus } from "./first-run";
import type { AgentConnectionsData } from "./agent-connections";
import { useAuth } from "./auth/AuthBoundary";
import { ChiefStart } from "./chief/ChiefStart";
import { InlineCard, InlineCardReceipt } from "./chief/InlineCard";
import { loadChiefSourceHint } from "./github";
import { EmptyList } from "./components/EmptyList";
import { useMissingChiefModel } from "./useFirstModelChoice";
import { noModelNoticeMessage } from "./first-model.mjs";
import { dismissQuestion, useChiefConversations, useEndedQuestions } from "./chief/chief-conversations";
import { canApplyConversationResponse, evictCachedConversationSnapshot, readCachedConversationSnapshot, updateCachedConversationEvents, writeCachedConversationSnapshot } from "./chief/chief-snapshot-cache.mjs";
import { useChiefProgressLabel } from "./chief/chief-progress";
import { createChiefStreamRecovery } from "./chief/chief-stream-recovery.mjs";
import { starterLabel } from "./chief-search.mjs";
import { spokenBy,unrecorded } from "./chief-speaker.mjs";
type Said={text:string;speaker?:string|null;own?:boolean};
import { ChatComposer } from "./components/ChatComposer";
import { wakeForProject } from "./chief-wake";
import { MessageBubble } from "./components/MessageBubble";
import { MediaCard } from "./MediaCard";
import type { ChiefMedia } from "./agent-events";
import { ChatTimestamp } from "./components/ChatTimestamp";
import { Panel, ReorderablePanels } from "./components/ReorderablePanels";
import { PageContent } from "./components/PageContent";
import { MarkdownView } from "./MarkdownView";
import { CHIEF_MESSAGE_LIMIT_BYTES, withinTextLimit } from "./text-limit.mjs";
import { followsAfterScroll } from "./scroll-pin.mjs";
import { useVirtualWindow, VIRTUAL_ROW } from "./hooks/useVirtualWindow";
import { singleFlight } from "./single-flight.mjs";
import { PageHeader } from "./components/PageHeader";
import { useLocalDraft } from "./components/useLocalDraft";
import { clearOperation,durableAction,pendingOperation,useIntelligence } from "./agent-intelligence";
import { ChiefAnswerComposer, IntelligenceInbox, isFreeformInput, pendingInbox } from "./IntelligenceInbox";
import { AskQuestionsFlow } from "./chief/AskQuestionsFlow";
import { questionSets, shouldUseQuestionFlow } from "./chief/ask-questions.mjs";
import { ConnectionRequests } from "./outbound/ConnectionRequests";
import { failedReadOutcome, isAccessRefusal, userMessage } from "./api-errors.mjs";
import { ThreadActivityIndicator } from "./components/ThreadActivityIndicator";
import { FailedTurn, type RefusedKey } from "./components/FailedTurn";
import { ModelFallbackAsk, type RetryReceipt } from "./components/ModelFallbackAsk";
import { StatusRegion } from "./components/StatusRegion";
import { Button } from "./components/ui/button";
import { Skeleton } from "./components/ui/skeleton";
import type { ThreadActivityStatus } from "./useThreadActivityStatus";
import type { ThreadSummary } from "./thread-shapes";
import { THREAD_ACTIVITY_FRESHNESS_MS } from "./thread-activity.mjs";
import { useScrollbarSize } from "./components/useScrollbarSize";
import { PRODUCT_NAME } from "./product-name.mjs";

type ConversationScope="personal";
type Admission={operationId:string;deliveryId:string;text:string;state:string;result?:{code?:string;error?:string;agentSessionId?:string}};
// `access` "participant": a member who did not start it takes part in the Slack thread it came from. They message it too; each message acts with their own permissions. "reader": the starter added them, and they only read it. Anyone who can message it can answer Chief's questions; a reader cannot.
type Conversation={id:string;orgId?:string;projectId?:string|null;scope?:ConversationScope;access?:"owner"|"participant"|"reader";agentSessionId?:string|null;title?:string;starterName?:string|null;said?:Said[];postsToSlackThread?:boolean;createdAt?:string;events?:any[];streamCursor?:AgentStreamCursor;pendingMessages?:Admission[]};

/** How long a sent Stop stays pressed when the turn does not end. */
const STOP_RETRY_MS=30_000;

export function SystemConversation({firstRun,connectData,onSourceSaved,onBrowserOnly,browserOnlyBusy,active,orgId,projectId,threads,getThreadActivity,onThreadReferencesChange,onOpenThread,onOpenSearch,routeConversationId,onConversationChange,onConversationLoaded}:{firstRun?:FirstRunStatus;connectData:AgentConnectionsData|null;onSourceSaved:()=>void;onBrowserOnly:()=>void;browserOnlyBusy:boolean;active:boolean;orgId:string;projectId:string;threads:ThreadSummary[];getThreadActivity:(id:string)=>ThreadActivityStatus;onThreadReferencesChange:(hasReferences:boolean)=>void;onOpenThread:(id:string)=>void;onOpenSearch:()=>void;routeConversationId?:string|null;onConversationChange?:(id:string|null)=>void;onConversationLoaded?:(conversation:{orgId?:string;projectId?:string|null})=>void}) {
  const { session } = useAuth();
  const guideHiddenKey = `studio:first-run:${session.user.id}:${orgId}:hidden`;
  const [guideHidden, setGuideHidden] = useState(() => {
    try { return sessionStorage.getItem(guideHiddenKey) === "yes"; } catch { return false; }
  });
  const [guideReopened, setGuideReopened] = useState(false);
  const hideGuide = () => {
    try { sessionStorage.setItem(guideHiddenKey, "yes"); } catch { /* Hide for this mounted visit. */ }
    setGuideHidden(true);
    setGuideReopened(false);
  };
  const setupUnfinished = Boolean(firstRun && connectData && !(firstRun.localAgentConnected && (firstRun.hostedCoding || firstRun.codingSubscription)) && !connectData?.browserOnlyOrgIds?.includes(orgId));
  const showGuide = active && !guideHidden && setupUnfinished;
  const showReopenGuide = active && guideHidden && setupUnfinished;
  // Chief sessions belong to a project: each runs in that project's workspace with its files.
  // Chief opens as a new, empty chat on bare #system; #system&conversation=<id> opens that conversation.
  const queryClient=useQueryClient();
  const userId=apiSession()?.user.id||"";
  const beginsToWrite=projectId?()=>wakeForProject(projectId):undefined;
  const [conversationId,setConversationId]=useState<string|null>(()=>routeConversationId??null);
  const conversationIdRef=useRef<string|null>(conversationId);
  conversationIdRef.current=conversationId;
  const initialSnapshotRef=useRef<Conversation|undefined|null>(null);
  if(initialSnapshotRef.current===null){
    initialSnapshotRef.current=readCachedConversationSnapshot<Conversation>(queryClient,orgId,projectId,userId,routeConversationId??null);
  }
  const initialSnapshot=initialSnapshotRef.current;
  // History's empty state describes a list that loaded; a failed load shows its error instead.
  // Stored titles and what waits for the member, from the same list MCP's `read discovery` returns.
  const chief=useChiefConversations(orgId,projectId,active);
  const catalogError=chief.error;
  const missingModel=useMissingChiefModel(active);
  const modelNotice=missingModel&&<EmptyList message={noModelNoticeMessage(missingModel.role,missingModel.administrators)} action={missingModel.role==="admin"?{label:"Choose Chief’s model",onClick:()=>{window.location.hash="#settings/instance-inference";}}:undefined}/>;
  const endedQuestions=useEndedQuestions(orgId,projectId,conversationId,active);
  const [projection,setProjection]=useState(()=>projectAgentConversation(initialSnapshot?.events||[]));
  const [loadingSnapshot,setLoadingSnapshot]=useState(()=>Boolean(routeConversationId&&!initialSnapshot));
  const [participant,setParticipant]=useState(()=>initialSnapshot?.access==="participant"||initialSnapshot?.access==="reader");
  const [readOnly,setReadOnly]=useState(()=>initialSnapshot?.access==="reader");
  const [postsToSlack,setPostsToSlack]=useState(()=>initialSnapshot?.postsToSlackThread===true);
  // A reader reads someone else's conversation: its messages are the starter's, not "You".
  const [starterName,setStarterName]=useState(()=>initialSnapshot?.starterName||"");
  // Studio's record of who sent each message (`Name: words` from a chat thread or a teammate).
  const [said,setSaid]=useState<Said[]>(()=>initialSnapshot?.said||[]);
  const [cachedTitle,setCachedTitle]=useState(()=>initialSnapshot?.title||"");
  const {messages,threadAnchors,orphanThreadAnchors,mediaAnchors,orphanMediaAnchors,inlineCard,previousInlineCards}=projection;
  // A shared conversation's message sent after the page read the sender record (a teammate's,
  // or one typed in the chat thread) would show under the starter: read the record again, once
  // for each such set of messages.
  const saidRead=useRef("");
  const missingSaid=participant||postsToSlack?unrecorded(messages.filter(message=>message.role==="user").map(message=>message.text),said):[];
  const missingSaidKey=missingSaid.length?`${conversationId}\u0000${missingSaid.join("\u0000")}`:"";
  useEffect(()=>{
    if(!active||!conversationId||!missingSaidKey||saidRead.current===missingSaidKey)return;
    const abort=new AbortController();const id=conversationId;
    const timer=setTimeout(()=>{
      request<Conversation>(`/api/v1/conversations/${encodeURIComponent(id)}`,{signal:abort.signal})
        .then(conversation=>{saidRead.current=missingSaidKey;if(conversationIdRef.current===id)setSaid(conversation.said||[]);})
        .catch(()=>{if(!abort.signal.aborted)saidRead.current=missingSaidKey;});
    },400);
    return ()=>{clearTimeout(timer);abort.abort();};
  },[active,conversationId,missingSaidKey]);
  const chiefMedia=(items:ChiefMedia[]|undefined)=>{
    if(!items?.length)return null;
    return <MediaCard bare card={{
      key:`chief-media:${items[0].mediaId}`,
      label:null,
      by:null,
      count:items.length,
      rows:items.map(item=>[{key:item.mediaId,kind:"html" as const,name:item.caption,src:item.url,shareable:true}]),
    }}/>;
  };
  // The card the hint at Send shows before Chief's turn; the latest placed card, read when the hint answers.
  const [earlyCard,setEarlyCard]=useState<EarlyCard|null>(null);
  const latestCard=useRef<PlacedCard|null>(projection.inlineCard);
  // The inline card renders into this one element, from one fixed place in the React tree, and the
  // anchor where it shows adopts the element. Its anchor moves (after the message, into Chief's
  // reply when its text lands, the early slot), but the card never remounts, so its state stays.
  // Moving the element drops focus, so the field the person was in is focused again in the new anchor.
  const [cardHost]=useState(()=>{
    const host=document.createElement("div");
    host.tabIndex=-1;
    host.className="focus:outline-none";
    return host;
  });
  const cardFocus=useRef<HTMLElement|null>(null);
  const pendingCardJump=useRef(0);
  const focusCard=useCallback(()=>{
    const reduced=window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;
    cardHost.scrollIntoView({behavior:reduced?"auto":"smooth",block:"nearest"});
    cardHost.focus({preventScroll:true});
  },[cardHost]);
  const adoptCard=useCallback((anchor:HTMLDivElement|null)=>{
    // React detaches the old anchor's ref before it removes the anchor, while focus is still inside.
    if(!anchor){if(document.activeElement instanceof HTMLElement&&cardHost.contains(document.activeElement))cardFocus.current=document.activeElement;return;}
    anchor.appendChild(cardHost);
    if(pendingCardJump.current>0){
      pendingCardJump.current=0;
      cardFocus.current=null;
      window.requestAnimationFrame(()=>{if(cardHost.isConnected)focusCard();});
      return;
    }
    const focused=cardFocus.current;cardFocus.current=null;
    if(focused&&cardHost.contains(focused)&&(!document.activeElement||document.activeElement===document.body))focused.focus({preventScroll:true});
  },[cardHost,focusCard]);
  const hasThreadReferences=threadAnchors.size>0||orphanThreadAnchors.size>0;
  const [draft,setDraft,clearDraft,copyDraftTo]=useLocalDraft([orgId,"chief",conversationId||"new","composer"]);
  const [pending,setPending]=useState(false);
  const [responding,setResponding]=useState(false);
  const ownResponse=useRef(observeChiefResponse(initialSnapshot?.events||[],undefined,initialSnapshot?.agentSessionId??null));
  const ownContact=useRef<ChiefResponseContact>({down:true,receivedAt:null,accessStatus:null});
  const [,setOwnRevision]=useState(0);
  const ownExpiry=useRef<number|null>(null);
  const [outbox,setOutbox]=useState<PendingMessage|null>(null);
  const [admissions,setAdmissions]=useState<Admission[]>(()=>(initialSnapshot?.pendingMessages||[]).filter(item=>!receivedPendingMessage(initialSnapshot?.events||[],{...item,seen:[]})));
  const [sessionEnded,setSessionEnded]=useState(false);
  const [sendTooLarge,setSendTooLarge]=useState(false);
  const [turnTooLarge,setTurnTooLarge]=useState(false);
  const requestTooLarge=sendTooLarge||turnTooLarge;
  const [,setPendingOpRevision]=useState(0);
  const [stopping,setStopping]=useState(false);
  // `error` is the composer's own: a send's refusal or uncertain outcome, its size, an ended session.
  // A refused read is `accessError`, a failed turn `turnError` or `deliveryError`, and an awaited
  // reply whose reads stopped `stalled` (with the control that restarts them), all shown in the
  // conversation; `loadError` and `catalogError` show there only when the conversation shows nothing else.
  const [error,setError]=useState("");const [loadError,setLoadError]=useState("");const [deliveryError,setDeliveryError]=useState("");
  const [accessError,setAccessError]=useState("");const [turnError,setTurnError]=useState("");const [failedModel,setFailedModel]=useState<string|undefined>();const [refusedKey,setRefusedKey]=useState<RefusedKey|undefined>();const [failedReason,setFailedReason]=useState("");const [stalled,setStalled]=useState("");
  const container=useRef<HTMLDivElement>(null);const messageListRef=useRef<HTMLDivElement>(null);const stream=useRef<AbortController|null>(null);
  useScrollbarSize(container);
  const delivery=useRef<AbortController|null>(null);
  const events=useRef<any[]>(initialSnapshot?.events||[]);
  const streamCursor=useRef<AgentStreamCursor|null>(initialSnapshot?.streamCursor??null);
  const awaitingDelivery=useRef<PendingMessage|undefined>(undefined);
  const followLatest=useRef(true);
  const lastScrollTop=useRef(0);
  const reopenGuide = () => {
    try { sessionStorage.removeItem(guideHiddenKey); } catch { /* Reopen for this mounted visit. */ }
    followLatest.current = false;
    if (container.current) {
      container.current.scrollTop = 0;
      lastScrollTop.current = 0;
    }
    setGuideReopened(true);
    setGuideHidden(false);
  };
  const messageWindow=useVirtualWindow({
    count:messages.length,
    threshold:50,
    estimateRowHeight:120,
    overscan:10,
    containerRef:messageListRef,
    resetKey:conversationId||"new",
    initialAnchor:"bottom",
    preserveAnchor:()=>!followLatest.current,
  });
  const generation=useRef(0);
  const viewingConversation=useRef(false);
  viewingConversation.current=active;
  const [connectionRevision,setConnectionRevision]=useState(0);
  const intelligence=useIntelligence(orgId,undefined,conversationId||undefined,{
    active:active&&!!conversationId&&!accessError,poll:false,
  });
  const refreshConnections=()=>setConnectionRevision(value=>value+1);
  function refreshPanels(){intelligence.refresh();refreshConnections();}
  function refreshOwnPresentation():void {
    if(ownExpiry.current!==null){window.clearTimeout(ownExpiry.current);ownExpiry.current=null;}
    const contact=ownContact.current;
    const status=chiefResponsePresentation(ownResponse.current,contact,Date.now());
    const lifecycle=ownResponse.current.sessionId?ownResponse.current.sessions.get(ownResponse.current.sessionId):undefined;
    const hasActiveTurn=!!lifecycle&&!lifecycle.terminal&&!lifecycle.waiting&&lifecycle.active.size>0;
    if(contact.down&&contact.accessStatus===null&&(status.working||hasActiveTurn)&&!status.reconnecting&&contact.receivedAt!==null){
      const remaining=contact.receivedAt+THREAD_ACTIVITY_FRESHNESS_MS-Date.now();
      if(remaining>0)ownExpiry.current=window.setTimeout(()=>{ownExpiry.current=null;setOwnRevision(value=>value+1);},remaining);
    }
    setOwnRevision(value=>value+1);
    streamRecovery.current?.syncWaiting();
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
    setAccessError(cause instanceof ApiError&&cause.status===403?"You don't have access to this conversation.":userMessage(cause));return true;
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
  /** The visibilitychange, window-focus, and online recovery of the open conversation; the stalled line's control runs it too. */
  const resumeReads=useRef(()=>{});
  const streamRecovery=useRef<ReturnType<typeof createChiefStreamRecovery>|null>(null);
  const [dismissedQuestionSets,setDismissedQuestionSets]=useState<Record<string,boolean>>({});
  const [selectedQuestionSetKey,setSelectedQuestionSetKey]=useState<string|null>(null);
  useEffect(()=>{setDismissedQuestionSets({});setSelectedQuestionSetKey(null);},[conversationId]);
  const inputs=readOnly?[]:intelligence.inputs;
  // A question that leaves the page was answered or has ended; only the list of ended ones says so.
  const openRequests=inputs.map(input=>input.inputRequestId).join("\n");
  const shownRequests=useRef<string[]>([]);
  const refreshEndedQuestions=endedQuestions.invalidate;
  useEffect(()=>{
    const open=openRequests?openRequests.split("\n"):[];
    const left=shownRequests.current.some(id=>!open.includes(id));
    shownRequests.current=open;
    if(left)refreshEndedQuestions();
  },[openRequests,refreshEndedQuestions]);
  const pendingInputs=pendingInbox({inputs}).inputs;
  const openQuestionSets=questionSets(inputs);
  const flowQuestionSets=openQuestionSets.filter(shouldUseQuestionFlow);
  const activeQuestionSet=conversationId
    ? (selectedQuestionSetKey?flowQuestionSets.find(set=>set.key===selectedQuestionSetKey&&!dismissedQuestionSets[set.key]):undefined)
      ??flowQuestionSets.find(set=>!dismissedQuestionSets[set.key])
      ??null
    : null;
  const excludedInboxIds=activeQuestionSet?new Set<string>(activeQuestionSet.allIds):undefined;
  const freeformInputs=pendingInputs.filter(isFreeformInput);
  const unifiedAnswerInput=!activeQuestionSet&&conversationId&&freeformInputs.length===1?freeformInputs[0]:null;
  const ownWait={awaitingDelivery:deliveryWaiting(),waitingForInput:pendingInputs.length>0};
  const ownStatus=chiefResponsePresentation(ownResponse.current,ownContact.current,Date.now(),ownWait);
  // A running ask: Chief is working on it, writes its answer or waits for one. Stop is offered for
  // it, except once its reads stopped (`stalled`): Send is free again then.
  const askRunning=!!conversationId&&!sessionEnded&&((!stalled&&chiefResponseRunning(ownResponse.current,ownContact.current,ownWait))||pendingInputs.length>0);
  const canStopAsk=(!postsToSlack&&!participant)||said.at(-1)?.own||pendingInputs.some(input=>input.respondentId===session.user.id)
    ||session.organizations.some(org=>org.id===orgId&&org.canManageOrganization);
  // A sent Stop stays pressed until its turn has ended. If that takes too long, or the end was
  // missed, it can be pressed again: stopping twice is safe.
  useEffect(()=>{
    if(!stopping)return;
    if(!askRunning){setStopping(false);return;}
    const retry=window.setTimeout(()=>setStopping(false),STOP_RETRY_MS);
    return ()=>window.clearTimeout(retry);
  },[stopping,askRunning]);
  /** The sent message has not reached Chief yet. */
  function deliveryWaiting():boolean {
    return !!awaitingDelivery.current&&!receivedPendingMessage(events.current,awaitingDelivery.current);
  }
  function ownResponseWaiting():boolean {
    return deliveryWaiting()||(ownContact.current.accessStatus===null&&chiefTurnActive(ownResponse.current));
  }
  function publish(next:any[],runtimeEvent?:Parameters<typeof observeChiefResponse>[0][number],sessionId?:string){
    const changed=next!==events.current;events.current=next;
    if(changed){
      const projected=projectAgentConversation(next);
      latestCard.current=projected.inlineCard;
      setProjection(projected);
      onThreadReferencesChange(projected.threadAnchors.size>0||projected.orphanThreadAnchors.size>0);
    }else if(!next.length)onThreadReferencesChange(false);
    setOutbox(current=>current&&receivedPendingMessage(next,current)?null:current);
    setAdmissions(current=>current.filter(item=>!receivedPendingMessage(next,{...item,seen:[]})));
    if(runtimeEvent)ownResponse.current=observeChiefResponse([runtimeEvent],ownResponse.current,sessionId);
    if(runtimeEvent?.type==="turn.started"){setTurnError("");setStopping(false);}
    // A failure on the live stream ends the wait for the sent message, even when the turn
    // failed before the runtime recorded the message: the failure shows in its place.
    if(runtimeEvent?.type==="turn.failed"||runtimeEvent?.type==="session.failed")awaitingDelivery.current=undefined;
    const activeId=conversationIdRef.current;
    if(activeId&&(changed||runtimeEvent)){
      updateCachedConversationEvents(queryClient,orgId,projectId,userId,activeId,{
        events:next,
        streamCursor:streamCursor.current,
        agentSessionId:sessionId??ownResponse.current.sessionId??undefined,
      });
    }
    refreshOwnPresentation();
    const waiting=ownResponseWaiting();
    setResponding(waiting);if(!waiting)awaitingDelivery.current=undefined;
    const latestFailure=waiting?undefined:latestTurnFailure(next);
    setTurnTooLarge(latestFailure?.code==="model_request_too_large");setFailedModel(latestFailure?.model);
    setFailedModel(latestFailure?.model);
    setRefusedKey(latestFailure?.refusedKey);
    setFailedReason(latestFailure?.code||"");
    setDeliveryError(agentDeliveryError(next,apiSession()?.user.id)||(waiting?"":agentResponseError(next)));
  }
  async function readSnapshot(id:string,signal:AbortSignal){
    const current=generation.current;
    const conversation=await request<Conversation>(`/api/v1/conversations/${encodeURIComponent(id)}`,{signal});
    if(!canApplyConversationResponse({signal,expectedGeneration:current,currentGeneration:generation.current,expectedConversationId:id,currentConversationId:conversationIdRef.current}))return;
    onConversationLoaded?.(conversation);
    setParticipant(conversation.access==="participant"||conversation.access==="reader");setReadOnly(conversation.access==="reader");setPostsToSlack(conversation.postsToSlackThread===true);setStarterName(conversation.starterName||"");setSaid(conversation.said||[]);
    const merged=mergeAgentHistory(events.current,conversation.events||[]);
    ownResponse.current=observeChiefResponse(merged,ownResponse.current,conversation.agentSessionId??null);
    updateOwnContact({receivedAt:Date.now(),accessStatus:null});setAccessError("");setStalled("");
    const cursor=conversation.streamCursor;
    if(cursor&&(streamCursor.current?.sessionId!==cursor.sessionId||cursor.nextIndex>streamCursor.current.nextIndex))streamCursor.current=cursor;
    const queued=(conversation.pendingMessages||[]).filter(item=>!receivedPendingMessage(merged,{...item,seen:[]}));
    setAdmissions(queued);
    const waiting=queued.filter(item=>item.state!=="rejected"&&item.result?.code!=="workspace_start_failed").at(-1);
    if(waiting&&!awaitingDelivery.current)awaitingDelivery.current={...waiting,seen:[]};
    writeCachedConversationSnapshot(queryClient,orgId,projectId,userId,id,{...conversation,events:merged,streamCursor:streamCursor.current??cursor,pendingMessages:queued},mergeAgentHistory);
    if(conversation.title)setCachedTitle(conversation.title);
    publish(merged);
    setLoadingSnapshot(false);
    setLoadError("");
    return conversation;
  }
  async function observeAccepted(targetId:string,operationId:string,controller:AbortController,current:number,startFailed=false){
    const isCurrent=()=>stream.current===controller&&canApplyConversationResponse({signal:controller.signal,expectedGeneration:current,currentGeneration:generation.current,expectedConversationId:targetId,currentConversationId:conversationIdRef.current});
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
          status=await request(`/api/v1/conversations/${encodeURIComponent(targetId)}/messages/${encodeURIComponent(operationId)}?wait=true`,{signal:controller.signal});
          failures=0;
          streamRecovery.current?.noteStreamActivity();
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
    const isCurrent=()=>stream.current===controller&&canApplyConversationResponse({signal:controller.signal,expectedGeneration:current,currentGeneration:generation.current,expectedConversationId:targetId,currentConversationId:conversationIdRef.current});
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
          await consumeNdjson(`/api/v1/conversations/${encodeURIComponent(targetId)}/stream?${query}`,event=>{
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
            publish(next,event,sessionId);
            if(event.type==="input.requested"||event.type==="input.resolved")intelligence.refresh();
            let authorization=event;
            while(authorization?.type==="subagent.event")authorization=authorization.data?.event;
            if(authorization?.type==="authorization.required"||authorization?.type==="authorization.completed")refreshConnections();
            // The harness writes this line, so its text is never shown: only the fixed line.
            if(event.error)setTurnError(STOPPED_TURN);
          },controller.signal,()=>{
            if(!isCurrent())return;
            if(!opened){opened=true;ownResponse.current=observeChiefResponse([],ownResponse.current,sessionId);}
            streamRecovery.current?.noteStreamActivity();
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
  function select(id:string|null){
    const previousId=conversationIdRef.current;
    if(previousId&&previousId!==id&&events.current.length>0){
      updateCachedConversationEvents(queryClient,orgId,projectId,userId,previousId,{
        events:events.current,
        streamCursor:streamCursor.current,
        agentSessionId:ownResponse.current.sessionId??undefined,
        pendingMessages:admissions,
      });
    }
    stream.current?.abort();
    delivery.current=null;
    generation.current++;
    setPending(false);
    setStopping(false);
    setOutbox(null);
    followLatest.current=true;
    pendingCardJump.current=0;
    setEarlyCard(null);
    setError("");setLoadError("");setDeliveryError("");setAccessError("");setTurnError("");setFailedReason("");setStalled("");
    setSessionEnded(false);setSendTooLarge(false);setTurnTooLarge(false);
    const cached=readCachedConversationSnapshot<Conversation>(queryClient,orgId,projectId,userId,id);
    if(id&&cached){
      const cachedEvents=cached.events||[];
      const projected=projectAgentConversation(cachedEvents);
      events.current=cachedEvents;
      streamCursor.current=cached.streamCursor??null;
      latestCard.current=projected.inlineCard;
      setProjection(projected);
      setCachedTitle(cached.title||"");
      onThreadReferencesChange(projected.threadAnchors.size>0||projected.orphanThreadAnchors.size>0);
      ownResponse.current=observeChiefResponse(cachedEvents,undefined,cached.agentSessionId??null);
      updateOwnContact({down:true,receivedAt:null,accessStatus:null});
      const queued=(cached.pendingMessages||[]).filter(item=>!receivedPendingMessage(cachedEvents,{...item,seen:[]}));
      setAdmissions(queued);
      const waiting=queued.filter(item=>item.state!=="rejected"&&item.result?.code!=="workspace_start_failed").at(-1);
      awaitingDelivery.current=waiting?{...waiting,seen:[]}:undefined;
      setResponding(ownResponseWaiting());
      setLoadingSnapshot(false);
    }else{
      ownResponse.current=observeChiefResponse([]);
      updateOwnContact({down:true,receivedAt:null,accessStatus:null});
      onThreadReferencesChange(false);
      setResponding(false);
      setAdmissions([]);
      awaitingDelivery.current=undefined;
      setProjection(projectAgentConversation([]));
      latestCard.current=null;
      events.current=[];
      streamCursor.current=null;
      setCachedTitle("");
      setLoadingSnapshot(Boolean(id));
    }
    conversationIdRef.current=id;
    setConversationId(id);
  }
  function startNew(transferDraft=false){
    if(pending)return;
    if(transferDraft)copyDraftTo([orgId,"chief","new","composer"]);
    select(null);
    setParticipant(false);setReadOnly(false);setPostsToSlack(false);setStarterName("");setSaid([]);
    onConversationChange?.(null);
  }
  function remember(conversation:Conversation){
    conversationIdRef.current=conversation.id;
    setConversationId(conversation.id);
    if(conversation.title)setCachedTitle(conversation.title);
    writeCachedConversationSnapshot(queryClient,orgId,projectId,userId,conversation.id,conversation,mergeAgentHistory);
    chief.invalidate();
    if(viewingConversation.current)onConversationChange?.(conversation.id);
  }
  useEffect(()=>{
    if(!active||routeConversationId===undefined)return;
    if(routeConversationId!==conversationIdRef.current)select(routeConversationId);
  },[active,routeConversationId]);
  useEffect(()=>{
    if(!active||!conversationId||(routeConversationId!==undefined&&conversationId!==routeConversationId))return;const abort=new AbortController();
    const identity=pendingOperation<{text:string}>(`chief-message:${conversationId}`);if(identity)setDraft(identity.value.text);
    const readSnapshotSafe=async()=>{
      const current=generation.current;
      try{
        return await readSnapshot(conversationId,abort.signal);
      }catch(cause){
        if(canApplyConversationResponse({signal:abort.signal,expectedGeneration:current,currentGeneration:generation.current,expectedConversationId:conversationId,currentConversationId:conversationIdRef.current})){
          if(isAccessRefusal(cause)||(cause instanceof ApiError&&cause.status===404)){
            evictCachedConversationSnapshot(queryClient,orgId,projectId,userId,conversationId);
          }
          setLoadingSnapshot(false);
          failedObservation(cause);
        }
        return undefined;
      }
    };
    const openStream=(conversation:Conversation)=>{
      if(delivery.current||(stream.current&&!stream.current.signal.aborted))return;
      const queued=conversation.pendingMessages?.filter(item=>item.state!=="rejected").at(-1);
      const startFailed=conversation.pendingMessages?.some(item=>item.result?.code==="workspace_start_failed");
      if(queued||conversation.agentSessionId&&!startFailed){
        const controller=new AbortController();stream.current=controller;
        recovery.noteStreamActivity();
        if(queued)void observeAccepted(conversationId,queued.operationId,controller,generation.current,queued.result?.code==="workspace_start_failed");
        else void observe(conversationId,conversation.agentSessionId??undefined,controller,generation.current);
      }
    };
    const load=singleFlight(async()=>{
      if(delivery.current||stream.current&&!stream.current.signal.aborted)return;
      const conversation=await readSnapshotSafe();
      if(conversation)openStream(conversation);
    });
    const recovery=createChiefStreamRecovery({
      isWaiting:()=>ownResponseWaiting(),
      hasActiveDelivery:()=>Boolean(delivery.current),
      getStream:()=>stream.current,
      getLastContactAt:()=>ownContact.current.receivedAt,
      refreshPanels,
      load,
      readSnapshot:readSnapshotSafe,
      openStream,
      abortStream:(controller:AbortController)=>{
        controller.abort();
        if(stream.current===controller)stream.current=null;
      },
    });
    streamRecovery.current=recovery;
    resumeReads.current=recovery.resume;
    void load();
    recovery.syncWaiting();
    window.addEventListener("focus",recovery.resume);
    window.addEventListener("online",recovery.resume);
    document.addEventListener("visibilitychange",recovery.resume);
    return()=>{
      recovery.stop();
      if(streamRecovery.current===recovery)streamRecovery.current=null;
      abort.abort();stream.current?.abort();
      if(ownExpiry.current!==null){window.clearTimeout(ownExpiry.current);ownExpiry.current=null;}
      window.removeEventListener("focus",recovery.resume);
      window.removeEventListener("online",recovery.resume);
      document.removeEventListener("visibilitychange",recovery.resume);
    };
  },[active,conversationId,routeConversationId]);
  useEffect(()=>{
    if(!active||!showGuide||!guideReopened)return;
    followLatest.current=false;
    const el=container.current;
    if(el){el.scrollTop=0;lastScrollTop.current=0;}
  },[active,showGuide,guideReopened]);
  useEffect(()=>{
    const el=container.current;if(!active||!el)return;
    // Setup is read from the top. Expanding a step must not follow the bottom
    // as if Chief had appended a reply.
    if(showGuide&&!messages.length&&!outbox&&!responding)return;
    const stick=()=>{if(followLatest.current){el.scrollTop=el.scrollHeight;lastScrollTop.current=el.scrollTop;}};
    stick();const observer=new ResizeObserver(stick);observer.observe(el);for(const child of el.children)observer.observe(child);
    return()=>observer.disconnect();
  },[active,messages,outbox,responding,showGuide]);
  async function send(overrideText?:string){
    const retryPending=conversationId?pendingOperation<{text:string}>(`chief-message:${conversationId}`):undefined;
    const text=overrideText??retryPending?.value.text??draft;
    if(pending||responding||sessionEnded||requestTooLarge||!text.trim())return;
    if(!withinTextLimit(text,CHIEF_MESSAGE_LIMIT_BYTES)){setError("Keep the message to 32,000 bytes or fewer.");return;}
    setPending(true);setResponding(true);followLatest.current=true;setError("");setDeliveryError("");setTurnError("");setFailedReason("");setStalled("");setSendTooLarge(false);setTurnTooLarge(false);
    const current=++generation.current;stream.current?.abort();const controller=new AbortController();stream.current=controller;delivery.current=controller;
    const ownsDelivery=()=>generation.current===current&&delivery.current===controller;
    // In parallel with the message, never waited on: a card now when the project has no code yet
    // and the message asks for it. A failure shows nothing; Chief's own Source result still places the card.
    setEarlyCard(null);
    const baseRevision=latestCard.current?.revision??0;
    const baseReplies=chiefReplyCount(messages);
    if(projectId&&overrideText===undefined)void loadChiefSourceHint(orgId,projectId,text).then(card=>{
      if(card&&generation.current===current&&earlyCardFits(baseRevision,latestCard.current))setEarlyCard({...card,baseRevision,baseReplies});
    },()=>{});
    const isCurrent=()=>!controller.signal.aborted&&ownsDelivery();
    let observing=false;
    let targetId=conversationId;
    let created:Conversation|undefined;
    const waiting=pendingMessage(events.current,text);
    awaitingDelivery.current=waiting;setOutbox(waiting);
    try{
      if(!targetId){
        const conversation:Conversation=await durableAction(`chief-create:${orgId}:${projectId}:personal`,{orgId,projectId,scope:"personal"},operation=>post<Conversation>("/api/v1/conversations",{...operation.value,operationId:operation.operationId}));
        if(!isCurrent())return;
        created=conversation;targetId=conversation.id;
      }
      const activeId=targetId;
      const receipt=await durableAction(`chief-message:${activeId}`,{text},operation=>{
        const waiting={...pendingMessage(events.current,operation.value.text),deliveryId:`${apiSession()?.user.id}:${operation.operationId}`};
        awaitingDelivery.current=waiting;setOutbox(waiting);
        return request(`/api/v1/conversations/${encodeURIComponent(activeId)}/messages`,{method:"POST",headers:{Prefer:"respond-async"},body:JSON.stringify({...operation.value,operationId:operation.operationId})});
      });
      if(!ownsDelivery())return;
      if(!receipt.state&&awaitingDelivery.current){const legacy={...awaitingDelivery.current,deliveryId:undefined};awaitingDelivery.current=legacy;setOutbox(legacy);}
      if(receipt.state&&awaitingDelivery.current){
        const admitted={...awaitingDelivery.current,deliveryId:receipt.deliveryId||awaitingDelivery.current.deliveryId!,operationId:receipt.operationId,state:receipt.state,result:receipt.result};
        awaitingDelivery.current=admitted;setOutbox(admitted);
        setAdmissions(items=>[...items.filter(item=>item.operationId!==admitted.operationId),admitted]);
        if(receipt.state==="complete")publish(events.current);
      }
      if(overrideText===undefined)clearDraft();
      if(created)remember(created);
      else chief.invalidate();
      // Delivery is complete; observing future events may never reach EOF.
      if(viewingConversation.current){
        const observer=controller.signal.aborted?new AbortController():controller;
        stream.current=observer;observing=true;
        streamRecovery.current?.noteStreamActivity();
        if(receipt.state&&receipt.state!=="complete")void observeAccepted(targetId,receipt.operationId,observer,current);
        else void observe(targetId,receipt.state==="complete"?receipt.result?.agentSessionId:receipt.agentSessionId,observer,current);
      }
    }catch(cause){if(isCurrent()&&(cause as Error).name!=="AbortError"){
      if(created){if(overrideText===undefined){copyDraftTo([orgId,"chief",created.id,"composer"]);clearDraft();}remember(created);}
      if(overrideText!==undefined&&targetId&&pendingOperation(`chief-message:${targetId}`))setDraft(overrideText);
      setError(userMessage(cause));
      awaitingDelivery.current=undefined;setOutbox(null);if(!denyOwnResponse(cause))setResponding(ownResponseWaiting());
      const ended=cause instanceof ApiError&&cause.status===410&&cause.code==="agent_session_ended";
      const tooLarge=cause instanceof ApiError&&cause.code==="model_request_too_large";
      if(tooLarge&&targetId)clearOperation(`chief-message:${targetId}`);
      setSessionEnded(ended);
      setSendTooLarge(tooLarge);
    }}
    finally{
      if(ownsDelivery()){
        delivery.current=null;setPending(false);
        if(!observing&&stream.current===controller)stream.current=null;
      }
    }
  }
  /** Try again sent the last message once more: show it and its answer as a send does. */
  function followRetry(id:string|null|undefined,receipt:RetryReceipt){
    if(!id||conversationIdRef.current!==id||!viewingConversation.current)return;
    setResponding(true);followLatest.current=true;setError("");setDeliveryError("");setTurnError("");setFailedReason("");setStalled("");
    const current=++generation.current;stream.current?.abort();const controller=new AbortController();stream.current=controller;
    if(receipt.text){const waiting=pendingMessage(events.current,receipt.text);awaitingDelivery.current=waiting;setOutbox(waiting);}
    streamRecovery.current?.noteStreamActivity();
    void observe(id,receipt.agentSessionId,controller,current);
  }
  /** Stop: cancels the running ask in this conversation, as a cancel over MCP does. Chief's
   * turn stops in its workspace; its stream then shows the turn ended. */
  async function stopAsk(){
    const id=conversationId;
    if(!id||stopping)return;
    setStopping(true);setError("");
    try{
      await durableAction(`chief-stop:${id}`,{},operation=>post(`/api/v1/conversations/${encodeURIComponent(id)}/cancellation`,{operationId:operation.operationId}));
      refreshPanels();endedQuestions.invalidate();chief.invalidate();
      resumeReads.current();
    }catch(cause){setStopping(false);setError(userMessage(cause,"Chief could not be stopped. Try again."));}
  }
  function recover(){startNew(true);}
  function discardPendingSend(){
    if(!conversationId||pending)return;
    clearOperation(`chief-message:${conversationId}`);
    setError("");
    setPendingOpRevision(value=>value+1);
    document.getElementById("system-message")?.focus();
  }
  const hasPendingSend=!!conversationId&&!!pendingOperation<{text:string}>(`chief-message:${conversationId}`);
  const recoveryAction=(sessionEnded||requestTooLarge)?{label:"Start new conversation",onSelect:recover}:undefined;
  const headerActions = (showSetupAction: boolean) => <div className="flex items-center gap-1">
    {showSetupAction && <Button type="button" variant="ghost" size="sm" className="text-muted-foreground" onClick={reopenGuide}>Finish setup</Button>}
    <Button type="button" variant="ghost" size="icon" aria-label="Search" title="Search (⌘K)" onClick={onOpenSearch}><Search/></Button>
    <Button type="button" variant="ghost" size="icon" aria-label="New chat" title="New chat" disabled={pending} onClick={()=>startNew()}><Plus/></Button>
  </div>;
  const current=chief.items.find(item=>item.id===conversationId);
  const waitingCount=chief.items.reduce((total,item)=>total+item.waiting,0);
  async function dismiss(requestId:string){
    if(!conversationId)return;
    try{await dismissQuestion(conversationId,requestId);endedQuestions.invalidate();chief.invalidate();}
    catch(cause){setError(userMessage(cause));}
  }
  // projectAgentConversation already deduplicates each turn's references; a child created again in a later turn shows there too.
  function threadReferences(ids:string[]|undefined){
    return ids?.map(id=><div key={id} data-chief-thread-reference={id} className="flex items-center gap-2 text-sm">
      <a className="min-w-0 cursor-pointer underline underline-offset-4 wrap-anywhere" href={`#${new URLSearchParams({thread:id})}`} onClick={event=>{if(event.button===0&&!event.metaKey&&!event.ctrlKey&&!event.shiftKey&&!event.altKey){event.preventDefault();onOpenThread(id);}}}>{threads.find(thread=>thread.id===id)?.title||"Open thread"}</a>
      <ThreadActivityIndicator {...getThreadActivity(id)} surface="chief" className="shrink-0"/>
    </div>);
  }
  // One inline card at most: Chief's latest card result, or the early card's single slot.
  const cardView=inlineCardView(earlyCard,inlineCard);
  const movedCards=movedInlineCards(earlyCard,inlineCard,previousInlineCards);
  // The early card answers the message on its own until Chief replies: no progress line, and no
  // line saying Chief's workspace is still starting, under it. Other errors still show.
  const cardQuiet=earlyCardQuiet(earlyCard,messages);
  const ownProgressLabel=useChiefProgressLabel(ownStatus.working&&!stalled&&!cardQuiet,ownStatus.label);
  const cardTargetIndex=cardView?.slot==="placed"
    ?(cardView.card.assistantId!==undefined
      ?messages.findIndex(message=>message.id===cardView.card.assistantId)
      :cardView.card.precedingId!==null
        ?messages.findIndex(message=>message.id===cardView.card.precedingId)
        :-1)
    :-1;
  const scrollToCard=useCallback(()=>{
    if(cardHost.isConnected){
      pendingCardJump.current=0;
      focusCard();
      return;
    }
    const el=container.current;
    if(!el)return;
    pendingCardJump.current=8;
    const list=messageListRef.current;
    if(list&&cardTargetIndex>=0&&messages.length>0&&cardTargetIndex<messages.length-1){
      const ratio=cardTargetIndex/messages.length;
      const estimated=list.offsetTop+ratio*list.scrollHeight-el.clientHeight/2;
      el.scrollTop=Math.max(0,Math.min(el.scrollHeight,estimated));
    }else{
      el.scrollTop=el.scrollHeight;
    }
  },[cardHost,cardTargetIndex,focusCard,messages.length]);
  useEffect(()=>{
    if(pendingCardJump.current<=0)return;
    if(!cardView){pendingCardJump.current=0;return;}
    if(cardHost.isConnected){
      pendingCardJump.current=0;
      focusCard();
      return;
    }
    const el=container.current;
    if(!el||!messageWindow.virtualized||cardTargetIndex<0){pendingCardJump.current=0;return;}
    pendingCardJump.current--;
    const prevTop=el.scrollTop;
    if(cardTargetIndex>=messageWindow.end){
      el.scrollTop=cardTargetIndex>=messages.length-1
        ?el.scrollHeight
        :Math.min(el.scrollHeight,el.scrollTop+Math.max(el.clientHeight,(cardTargetIndex-messageWindow.end+1)*120));
    }else if(cardTargetIndex<messageWindow.start){
      el.scrollTop=cardTargetIndex===0
        ?0
        :Math.max(0,el.scrollTop-Math.max(el.clientHeight,(messageWindow.start-cardTargetIndex)*120));
    }
    if(el.scrollTop===prevTop)pendingCardJump.current=0;
  },[cardHost,cardTargetIndex,cardView,focusCard,messageWindow.end,messageWindow.start,messageWindow.virtualized,messages.length]);
  function placedCard(place:"reply"|"after",id:string|null){
    if(cardView?.slot==="placed"){
      const card=cardView.card;
      if(place==="reply"?card.assistantId===id:card.assistantId===undefined&&card.precedingId===id)return <div ref={adoptCard}/>;
    }
    const receipts=movedCards.filter(receipt=>place==="reply"?receipt.assistantId===id:receipt.assistantId===undefined&&receipt.precedingId===id);
    if(!receipts.length)return null;
    return <>{receipts.map(receipt=><InlineCardReceipt key={receipt.kind} kind={receipt.kind} provider={receipt.provider} onJump={scrollToCard}/>)}</>;
  }
  const empty=messages.length===0&&!hasThreadReferences&&!cardView&&!outbox&&!admissions.length;
  // A new chat with nothing to report: the centred start, with the composer in it.
  const start=empty&&!conversationId&&!accessError&&!loadError&&!catalogError;
  const showLoading=loadingSnapshot&&empty&&!accessError&&!loadError;
  const firstUserText=messages.find(message=>message.role==="user")?.text;
  const firstAsk=(firstUserText!==undefined?spokenBy(firstUserText,said).words:undefined)||outbox?.text;
  return <ReorderablePanels scope="chief-panes" className="workspace-panes" hidden={!active}>
    <Panel id="chat" label="Chief" contentWidth="wide" surface="page">
      <PageContent width="conversation" className="conversation-header shrink-0">
        {start?<div className="page-header flex justify-end">{headerActions(false)}</div>:<PageHeader title={current?.title||cachedTitle||firstAsk||"Chief"} actions={headerActions(showReopenGuide)}/>}
        <ConnectionRequests key={conversationId||"new"} conversationId={conversationId||undefined} active={active} revision={connectionRevision} onRevoked={refreshConnections}/>
      </PageContent>
      <section className="conversation data-empty:justify-center data-empty:pb-16 [&[data-empty]>.messages]:flex-none" aria-label="Chief conversation" data-empty={(empty&&!showLoading&&!showGuide)||undefined}>
        <div className="messages data-start:flex data-start:flex-col data-start:justify-center" data-start={(start&&!showGuide)||undefined} ref={container} role="log" aria-label="Conversation" aria-live="polite" aria-busy={responding||showLoading} onScroll={event=>{const el=event.currentTarget;if(!el.clientHeight)return;followLatest.current=followsAfterScroll(followLatest.current,lastScrollTop.current,el);lastScrollTop.current=el.scrollTop;}}><PageContent width="conversation">
          {showLoading&&<div data-slot="chief-conversation-loading" className="flex flex-col gap-5 py-4">
            <StatusRegion className="sr-only">Loading conversation…</StatusRegion>
            <div className="flex justify-end">
              <div className="flex w-2/3 max-w-md flex-col items-end gap-2">
                <Skeleton className="h-3 w-12"/>
                <Skeleton className="h-11 w-full rounded-2xl"/>
              </div>
            </div>
            <div className="flex flex-col gap-2">
              <Skeleton className="h-3 w-14"/>
              <Skeleton className="h-4 w-5/6"/>
              <Skeleton className="h-4 w-4/5"/>
              <Skeleton className="h-4 w-2/3"/>
            </div>
          </div>}
          {empty&&!showLoading&&!accessError&&(loadError||catalogError)&&<p role="alert">{loadError||catalogError}</p>}
          {showGuide && <FirstRunGuide key={`${session.user.id}:${orgId}:${projectId}`} userId={session.user.id} orgId={orgId} projectId={projectId} status={firstRun!} defaultExpanded={guideReopened} onHide={hideGuide} connectGuideUrl={connectData?.connectGuideUrl} onSourceSaved={onSourceSaved} onBrowserOnly={onBrowserOnly} busy={browserOnlyBusy} />}
          {start&&!showGuide&&<ChiefStart notice={modelNotice} waiting={waitingCount} onShowWaiting={onOpenSearch} onReopenSetup={showReopenGuide?reopenGuide:undefined} onSuggestion={text=>{setDraft(text);document.getElementById("system-message")?.focus();}}
            composer={<ChatComposer label="Message Chief" onWriting={beginsToWrite} value={draft} error={error} disabled={pending} submitLabel="Send message" textareaProps={{id:"system-message",placeholder:"Ask Chief anything…",maxLength:CHIEF_MESSAGE_LIMIT_BYTES,onChange:event=>setDraft(event.target.value)}} onSubmit={()=>void send()}/>}/>}
          {threadReferences(orphanThreadAnchors.get(null))}
          {chiefMedia(orphanMediaAnchors.get(null))}
          {placedCard("after",null)}
          {(()=>{
            const firstUserMessageId=messages.find(first=>first.role==="user")?.id;
            const renderMessage=(message:(typeof messages)[number],index:number)=>message.role==="status"
              ? <>
                  <p role="status" data-chief-turn-status className="mt-1.5 mb-3 text-xs text-muted-foreground">{message.text}</p>
                  {threadReferences(orphanThreadAnchors.get(message.id))}
                  {chiefMedia(orphanMediaAnchors.get(message.id))}
                  {placedCard("after",message.id)}
                </>
              : <>
                  <ChatTimestamp at={message.at} previousAt={index?messages[index-1].at??null:undefined}/>
                  {(()=>{const spoken=message.role==="user"?spokenBy(message.text,said):undefined;return <MessageBubble author={message.role==="user"?(current&&current.startedBy!=="studio"&&message.id===firstUserMessageId?starterLabel(current.startedBy,current.client):spoken?.speaker||(participant?starterName||"Started by a teammate":"You")):message.author||"Chief"} outgoing={message.role==="user"} assistant={message.role==="assistant"}>{message.role==="assistant"?<><MarkdownView compact frontmatter={false} linkifySettings content={message.text}/>{chiefMedia(mediaAnchors.get(message.id))}{threadReferences(threadAnchors.get(message.id))}{placedCard("reply",message.id)}</>:spoken?.words??message.text}</MessageBubble>;})()}
                  {threadReferences(orphanThreadAnchors.get(message.id))}
                  {chiefMedia(orphanMediaAnchors.get(message.id))}
                  {placedCard("after",message.id)}
                </>;
            if(!messageWindow.virtualized){
              return messages.map((message,index)=><Fragment key={message.id||index}>{renderMessage(message,index)}</Fragment>);
            }
            return <div ref={messageListRef}>
              {messageWindow.topPad>0&&<div aria-hidden="true" style={{height:messageWindow.topPad}}/>}
              {messages.slice(messageWindow.start,messageWindow.end).map((message,offset)=>{
                const index=messageWindow.start+offset;
                return <div key={message.id||index} data-virtual-index={index} className={VIRTUAL_ROW}>{renderMessage(message,index)}</div>;
              })}
              {messageWindow.bottomPad>0&&<div aria-hidden="true" style={{height:messageWindow.bottomPad}}/>}
            </div>;
          })()}
          {(outbox||admissions.length>0)&&<ChatTimestamp at={new Date().toISOString()} previousAt={messages.length?messages.at(-1)!.at??null:undefined}/>}
          {admissions.filter(item=>item.deliveryId!==outbox?.deliveryId).map(item=><MessageBubble key={item.operationId} author="You" outgoing><span>{item.text}</span>{item.result?.code==="workspace_start_failed"?<p role="alert">{item.state==="pending"?"Your message is saved but was not delivered.":"Your message is saved, but delivery is not confirmed."} {item.result.error}</p>:item.result?.code==="workspace_waiting"&&item.state==="pending"?<p role="status">Your message is saved. {item.result.error}</p>:item.state==="rejected"&&<p role="alert">{item.result?.error||"The message could not be delivered."}</p>}</MessageBubble>)}
          {outbox&&<MessageBubble author="You" outgoing>{outbox.text}</MessageBubble>}
          {cardView?.slot==="early"&&<div ref={adoptCard}/>}
          {/* The card's one place in the React tree for the conversation's life; its anchor above shows it. A new `revision` reads again in place. */}
          {cardView&&createPortal(<InlineCard key={cardView.card.kind} orgId={orgId} projectId={projectId} card={cardView.card} revision={cardView.revision} onSaved={pending||responding||sessionEnded||requestTooLarge||hasPendingSend?undefined:repos=>{if(repos.length)void send(`Connected ${repos.join(", ")}. Please continue.`);}}/>,cardHost)}
          <FailedTurn message={turnError||deliveryError} model={turnError?undefined:failedModel} refusedKey={turnError?undefined:refusedKey} conversationId={conversationId}/>
          <ModelFallbackAsk conversationId={conversationId} reason={failedReason} reasonSentence={turnError||deliveryError} onRetry={receipt=>followRetry(conversationId,receipt)}/>
          {accessError&&<div className="flex flex-col items-start gap-3 py-4"><p role="alert" className="m-0 text-sm text-foreground">{accessError}</p><Button type="button" variant="secondary" size="sm" onClick={()=>startNew()}>Start new conversation</Button></div>}
          {stalled&&<div className="flex flex-wrap items-center gap-3 [&_p]:m-0"><p role="alert">{PRODUCT_NAME} stopped checking for Chief’s reply. {stalled}</p><Button type="button" variant="secondary" size="sm" onClick={()=>{document.getElementById("system-message")?.focus();resumeReads.current();}}>Check again</Button></div>}
          {ownStatus.working&&!stalled&&!cardQuiet&&<ThreadActivityIndicator surface="chief-response" animate label={ownProgressLabel}/>}
          {ownStatus.reconnecting&&!stalled&&<ThreadActivityIndicator surface="chief-response" animate={false} label={`Reconnecting to ${PRODUCT_NAME}…`}/>}
          <IntelligenceInbox
            conversationId={conversationId||undefined}
            inputs={inputs}
            inlineFreeform={!unifiedAnswerInput&&!activeQuestionSet}
            excludeInputIds={excludedInboxIds}
            onOpenQuestionFlow={flowQuestionSets.length>0?input=>{
              const key=input.inputEventId||input.inputRequestId||input.id;
              if(!key)return;
              setDismissedQuestionSets(prev=>{const next={...prev};delete next[key];return next;});
              setSelectedQuestionSetKey(key);
            }:undefined}
            onWriting={beginsToWrite}
            onReplied={()=>{intelligence.refresh();chief.invalidate();}}
          />
          {endedQuestions.items.map(question=><div key={question.requestId} role="status" className="flex flex-col gap-2 rounded-lg border border-border p-3 text-sm">
            <p className="m-0 wrap-anywhere">Chief asked: {question.question||question.prompt}</p>
            <div className="flex items-center justify-between gap-2"><p className="m-0 text-xs text-muted-foreground">{question.reason||"This conversation ended, so this question can no longer be answered."} {question.step||"Reply below to carry on, or dismiss it."}</p><Button type="button" size="sm" variant="ghost" onClick={()=>void dismiss(question.requestId)}><X/>Dismiss</Button></div>
          </div>)}
          {!accessError&&!loadingSnapshot&&intelligence.error&&!(cardQuiet&&intelligence.starting)&&<p role="alert">{intelligence.error}</p>}
        </PageContent></div>
        {!accessError&&(!start||showGuide)&&<PageContent width="conversation" className="conversation-composer shrink-0">{readOnly
          ? <p role="status" className="m-0 text-sm text-muted-foreground">You can read this conversation because the person who started it added you. To ask Chief something, start your own conversation.</p>
          : activeQuestionSet
          ? <>{canStopAsk&&<div className="mb-2 flex justify-end"><Button type="button" variant="ghost" size="sm" disabled={stopping} onClick={()=>void stopAsk()}><Square aria-hidden="true"/>Stop Chief</Button></div>}<AskQuestionsFlow
              key={activeQuestionSet.key}
              conversationId={conversationId!}
              inputs={activeQuestionSet.questions}
              heldCount={activeQuestionSet.heldCount}
              liftToasts={!empty}
              onReplied={()=>{intelligence.refresh();chief.invalidate();}}
              onDismiss={()=>{
                setDismissedQuestionSets(prev=>({...prev,[activeQuestionSet.key]:true}));
                setSelectedQuestionSetKey(prev=>prev===activeQuestionSet.key?null:prev);
              }}
            /></>
          : unifiedAnswerInput
          ? <>{canStopAsk&&<div className="mb-2 flex justify-end"><Button type="button" variant="ghost" size="sm" disabled={stopping} onClick={()=>void stopAsk()}><Square aria-hidden="true"/>Stop Chief</Button></div>}<ChiefAnswerComposer key={unifiedAnswerInput.inputRequestId} conversationId={conversationId!} input={unifiedAnswerInput} onWriting={beginsToWrite} liftToasts={!empty} onReplied={()=>{intelligence.refresh();chief.invalidate();}}/></>
          : modelNotice||<>{postsToSlack&&<p role="note" className="m-0 mb-2 text-xs text-muted-foreground">Answers also post in the Slack thread this conversation came from.</p>}<ChatComposer label="Message Chief" onWriting={beginsToWrite} liftToasts={!empty} value={draft} error={error} disabled={pending}
            stopAction={askRunning&&canStopAsk?{disabled:stopping,onStop:()=>void stopAsk()}:undefined} submitDisabled={responding} submitLabel={responding?"Waiting for Chief":hasPendingSend?"Retry message":"Send message"} textareaProps={{id:"system-message",placeholder:"Message Chief…",maxLength:CHIEF_MESSAGE_LIMIT_BYTES,readOnly:hasPendingSend,onChange:event=>setDraft(event.target.value)}} recoveryAction={recoveryAction} retryActions={!pending&&!responding&&hasPendingSend?{onRetry:()=>void send(),onDiscard:discardPendingSend}:undefined} onSubmit={()=>void send()}/></>
        }</PageContent>}
      </section>
    </Panel>
  </ReorderablePanels>;
}
