import { THREAD_ACTIVITY_FRESHNESS_MS } from "./thread-activity.mjs";

export const AGENT_WORKING_LABEL='Working on it…';
/** What a failed turn says when its event carries no sentence of its own. */
export const STOPPED_TURN='The agent stopped before it finished. Send your message again.';
/** Subtle status line shown in the transcript when a turn was cancelled by Stop. */
export const CANCELLED_TURN_LABEL='Stopped';
/** Subtle status line shown when a turn completes without any reply, card, or thread. */
export const EMPTY_TURN_LABEL='Chief didn’t return a reply. Send a message to try again.';
/** Readable per-tool progress label matching the MCP Chief progress phrases (`external_agents/chief.rs`). */
export function toolProgressLabel(tool:unknown,input?:unknown):string|null {
  if(typeof tool!=="string")return null;
  const name=tool.trim().replace(/^system_/,"");
  if(!name)return null;
  if(name==="context"){
    const kind=input&&typeof input==="object"?(input as {kind?:unknown}).kind:undefined;
    switch(kind){
      case "threads": return "Reading open threads…";
      case "thread": return "Reading thread details…";
      case "project": return "Checking project details…";
      case "document":
      case "revision": return "Reading a project document…";
      case "events": return "Checking recent activity…";
      default: return "Checking your team’s existing decisions…";
    }
  }
  switch(name){
    case "orient": return "Reading your project to get oriented…";
    case "load_skill": return "Reading its guide for this kind of work…";
    case "knowledge_context": return "Searching project knowledge…";
    case "decisions_list":
    case "decision_record": return "Checking your team’s existing decisions…";
    case "feature_context":
    case "knowledge_neighbors": return "Reading related knowledge…";
    case "knowledge_files": return "Reading and publishing your project’s knowledge…";
    case "media_files": return "Inspecting attached media…";
    case "create_prototype": return "Building an interactive prototype…";
    case "write_file":
    case "edit_file": return "Drafting documents…";
    case "read_file":
    case "list_files":
    case "glob":
    case "grep": return "Reading files…";
    case "memory_search":
    case "memory_remember":
    case "memory_forget": return "Checking team memory…";
    case "research_list":
    case "source_readiness":
    case "source_repositories_list":
    case "source_repositories_select": return "Checking your project’s repositories…";
    case "source_repositories_new": return "Preparing your new repository…";
    case "research_search": return "Searching your project’s code…";
    case "research_read": return "Reading your project’s code…";
    case "research_fetch":
    case "fetch_url": return "Reading a registered source…";
    case "search_web": return "Searching the web…";
    case "people_list":
    case "teammate_prepare": return "Checking who is on your team…";
    case "terminology_check":
    case "vocabulary_correct": return "Checking your team’s terms…";
    case "repositories_list":
    case "repository_checkout": return "Looking at your code…";
    case "restore_code_checkpoint": return "Restoring code checkpoint…";
    case "repository_submit": return "Submitting changes for review…";
    case "team_question":
    case "ask_question": return "Preparing a question for you…";
    case "create_thread": return "Starting a thread for the work…";
    case "team_progress": return "Updating thread progress…";
    case "delivery_run": return "Running delivery work…";
    case "coding_session": return "Checking the coding session…";
    case "team_complete": return "Completing thread delivery…";
    case "message_thread": return "Messaging the thread…";
    case "comment_thread": return "Commenting on the thread…";
    case "stop_thread": return "Stopping the thread…";
    case "team_status":
    case "pickup_comment": return "Checking thread status…";
    case "clock": return "Checking the current time…";
    case "bash": return "Working in its workspace…";
    case "signals_inspect":
    case "signals_investigate": return "Checking your project’s telemetry…";
    case "signals_lookup_error": return "Looking up an error record…";
    case "incidents_list":
    case "incident_get": return "Checking your project’s incidents…";
    default: return null;
  }
}
const TERMINAL_FINISH_REASONS=new Set(["stop","length","content-filter"]);
function actionsRequestedLabel(actions:unknown):string|null {
  if(!Array.isArray(actions)||actions.length===0)return null;
  for(let index=actions.length-1;index>=0;index--){
    const action=actions[index];
    if(!action||typeof action!=="object")continue;
    const record=action as {kind?:unknown;toolName?:unknown;name?:unknown;input?:unknown};
    const tool=record.kind==="load-skill"?"load_skill":record.toolName??record.name;
    const label=toolProgressLabel(tool,record.input);
    if(label)return label;
  }
  return null;
}
type ChiefSession={terminal:boolean;waiting:boolean;active:Set<string>;completed:Set<string>;streaming:Set<string>;stage:string};
export type ChiefResponseObservation={sessionId?:string;sessions:Map<string,ChiefSession>};
export type ChiefResponseContact={down:boolean;receivedAt:number|null;accessStatus:number|null};
type ChiefEvent={type?:string;$eve?:unknown;data?:{sessionId?:unknown;turnId?:unknown;messageDelta?:unknown;message?:unknown;finishReason?:unknown;name?:unknown;toolName?:unknown;actions?:unknown}|null};
function runtimeId(value:unknown):value is string {
  return typeof value==="string"&&!!value.trim();
}
function hasVisibleText(value:unknown):boolean {
  return typeof value==="string"&&!!value.trim();
}
/** Runtime identities and terminal facts, independent of local message admission. */
export function observeChiefResponse(events:ChiefEvent[],previous?:ChiefResponseObservation,sessionId?:string|null):ChiefResponseObservation {
  const sessions=new Map(previous?.sessions);
  const fallbackSession=sessionId===null?undefined:runtimeId(sessionId)?sessionId:previous?.sessionId;
  // Real Adam `session.started` events omit `data.sessionId` (identity comes from the
  // conversation's `agentSessionId` / stream parameter). In a multi-generation history
  // snapshot, only the final `session.started` boundary can belong to `fallbackSession`.
  let lastSessionBoundary=-1;
  for(let index=0;index<events.length;index++){
    const event=events[index];
    if(!event.$eve&&event.type==="session.started")lastSessionBoundary=index;
  }
  const hasSessionBoundary=lastSessionBoundary>=0;
  let session=hasSessionBoundary?undefined:fallbackSession;
  for(let index=0;index<events.length;index++){
    const event=events[index];
    if(event.$eve||typeof event.type!=="string")continue;
    const data=event.data||{};
    if(event.type==="session.started"){
      if(data.sessionId!==undefined)session=runtimeId(data.sessionId)?data.sessionId:undefined;
      else session=index===lastSessionBoundary?fallbackSession:undefined;
    }else if(runtimeId(data.sessionId))session=data.sessionId;
    else if(data.sessionId!==undefined)continue;
    if(!session)continue;
    let value=sessions.get(session);
    if(!value){value={terminal:false,waiting:false,active:new Set(),completed:new Set(),streaming:new Set(),stage:AGENT_WORKING_LABEL};sessions.set(session,value);}
    else if(value===previous?.sessions.get(session)){
      value={...value,active:new Set(value.active),completed:new Set(value.completed),streaming:new Set(value.streaming)};sessions.set(session,value);
    }
    if(["session.completed","session.failed","session.cancelled"].includes(event.type)){
      value.terminal=true;value.waiting=false;value.active.clear();value.streaming.clear();continue;
    }
    if(value.terminal)continue;
    if(event.type==="input.requested"||event.type==="session.waiting"){
      value.waiting=true;continue;
    }
    if(event.type==="input.resolved"){
      value.waiting=false;value.streaming.clear();value.stage=AGENT_WORKING_LABEL;continue;
    }
    if(!runtimeId(data.turnId))continue;
    if(["turn.completed","turn.failed","turn.cancelled"].includes(event.type)){
      value.completed.add(data.turnId);value.active.delete(data.turnId);value.streaming.delete(data.turnId);continue;
    }
    if(value.completed.has(data.turnId))continue;
    if(event.type==="turn.started"){
      if(!value.active.has(data.turnId)){value.active.add(data.turnId);value.streaming.delete(data.turnId);value.stage=AGENT_WORKING_LABEL;}
      // A history replayed over what the stream already showed repeats an earlier question before
      // this turn: the turn still starts after it, so it is no longer waiting for an answer.
      value.waiting=false;
    }
    if(!value.active.has(data.turnId))continue;
    if(["reasoning.appended","reasoning.completed"].includes(event.type)){value.waiting=false;value.streaming.delete(data.turnId);value.stage="Thinking…";}
    if(event.type==="action.input.appended"||event.type==="action.started"){value.waiting=false;value.streaming.delete(data.turnId);value.stage=toolProgressLabel(data.name??data.toolName)??AGENT_WORKING_LABEL;}
    if(event.type==="actions.requested"){value.waiting=false;value.streaming.delete(data.turnId);value.stage=actionsRequestedLabel(data.actions)??AGENT_WORKING_LABEL;}
    if(["step.started","action.result","action.completed"].includes(event.type)){value.waiting=false;value.streaming.delete(data.turnId);value.stage=AGENT_WORKING_LABEL;}
    if(event.type==="message.appended"&&hasVisibleText(data.messageDelta)){value.waiting=false;value.streaming.add(data.turnId);value.stage=AGENT_WORKING_LABEL;}
    if(event.type==="message.completed"){
      if(typeof data.finishReason==="string"&&TERMINAL_FINISH_REASONS.has(data.finishReason)){
        value.completed.add(data.turnId);value.active.delete(data.turnId);value.streaming.delete(data.turnId);value.stage=AGENT_WORKING_LABEL;continue;
      }
      if(hasVisibleText(data.message)){value.waiting=false;value.streaming.add(data.turnId);value.stage=AGENT_WORKING_LABEL;}
    }
  }
  return {sessionId:sessionId===null?undefined:runtimeId(sessionId)?sessionId:session,sessions};
}
function turnActive(session:ChiefSession|undefined):session is ChiefSession {
  return !!session&&!session.terminal&&!session.waiting&&session.active.size>0;
}
/** Whether a turn of the observed session has started and not ended. */
export function chiefTurnActive(observation:ChiefResponseObservation):boolean {
  return turnActive(observation.sessionId?observation.sessions.get(observation.sessionId):undefined);
}
export function chiefResponsePresentation(observation:ChiefResponseObservation,contact:ChiefResponseContact,now:number,options?:{awaitingDelivery?:boolean;waitingForInput?:boolean}):{working:boolean;reconnecting:boolean;label:string} {
  const denied=[401,403,404].includes(contact.accessStatus??0);
  const session=observation.sessionId?observation.sessions.get(observation.sessionId):undefined;
  const activeTurn=!denied&&!options?.waitingForInput&&turnActive(session);
  const streaming=activeTurn&&[...session.active].every(turnId=>session.streaming.has(turnId));
  const reconnecting=activeTurn&&contact.down&&(contact.receivedAt===null||now-contact.receivedAt>=THREAD_ACTIVITY_FRESHNESS_MS);
  const awaiting=!denied&&!reconnecting&&!streaming&&Boolean(options?.awaitingDelivery);
  return {working:(activeTurn&&!reconnecting&&!streaming)||awaiting,reconnecting,label:activeTurn?session?.stage||AGENT_WORKING_LABEL:AGENT_WORKING_LABEL};
}
/** Whether an ask still runs, so that it can be stopped: from its delivery until its turn has
 * ended. `working` above is only the working label, which hides while the answer's text streams. */
export function chiefResponseRunning(observation:ChiefResponseObservation,contact:ChiefResponseContact,options?:{awaitingDelivery?:boolean;waitingForInput?:boolean}):boolean {
  if([401,403,404].includes(contact.accessStatus??0))return false;
  return (!options?.waitingForInput&&chiefTurnActive(observation))||Boolean(options?.awaitingDelivery);
}

/** Project only Adam's authoritative message events; ignore tool/control envelopes. */
export type AgentModel = {provider?:string;modelId:string};
export type AgentMessage = {id:string;role:string;author?:string;text:string;model?:AgentModel;at?:string};
/** The open conversation's messages, kept for reload (`tab-cache.mjs`). Raise `version` when
 * `AgentMessage` changes in a way an older kept copy cannot render. */
export const CONVERSATION_SLOT = {
  name: "conversation",
  version: 1,
  valid: (kept: AgentMessage[]) => Array.isArray(kept) && kept.every(message => typeof message?.id === "string" && typeof message.text === "string"),
};

export const eventKey=(event:any)=>event.meta?.id||JSON.stringify(event);
/** History is ordered by the server; retain streamed events it has not copied yet. */
export function mergeAgentHistory(current:any[],history:any[]):any[]{
  const known=new Set(history.map(eventKey));
  const merged=[...history,...current.filter(event=>!known.has(eventKey(event)))];
  return merged.length===current.length&&merged.every((event,index)=>eventKey(event)===eventKey(current[index]))?current:merged;
}
export function appendAgentEvent(current:any[],event:any):any[]{
  if(event.$eve||current.some(value=>eventKey(value)===eventKey(event)))return current;
  return [...current,event];
}
export type PendingMessage={text:string;seen:string[];deliveryId?:string};
export function pendingMessage(events:any[],text:string):PendingMessage {
  return {text,seen:events.map(eventKey)};
}
export function receivedPendingMessage(events:any[],pending:PendingMessage):boolean {
  if(pending.deliveryId)return events.some(event=>event.type==="message.received"&&!event.data?.kind&&event.meta?.deliveryIds?.includes(pending.deliveryId));
  const seen=new Set(pending.seen);
  return events.some(event=>event.type==="message.received"&&!event.data?.kind&&sentAs(event.data?.message,pending.text)&&!seen.has(eventKey(event)));
}
/** Whether Chief received `text` as `message`: as typed, or as a teammate's `Name: words` in a
 * shared conversation, which Studio sends with the sender's name on one line before it. */
function sentAs(message:unknown,text:string):boolean {
  if(typeof message!=="string")return false;
  if(message===text)return true;
  const name=message.slice(0,-(text.length+2));
  return message.endsWith(`: ${text}`)&&name.length>0&&name.length<=200&&!name.includes("\n");
}
/** The runtime records its provider/model reference, including the outer router. */
function modelReference(value:unknown):AgentModel|undefined {
  if(typeof value!=="string"||!value||value==="dynamic"||value.length>512||/[\u0000-\u001f\u007f]/.test(value))return;
  const split=value.indexOf('/');
  if(split<1)return {modelId:value};
  const provider=value.slice(0,split);
  const labels:Record<string,string>={openrouter:"OpenRouter",tuara:"Tuara",openai:"OpenAI",anthropic:"Anthropic",codex:"Codex",google:"Google"};
  return {provider:labels[provider]??provider,modelId:value.slice(split+1)};
}
/** A card a tool result asks the web app to draw inline, as the person viewing it. `kind` picks
 * the component (`chief/InlineCard.tsx`); any kind without a dedicated widget falls back to a
 * generic link card (`summary` + `link`). */
export type InlineCardKind=
  |"github"
  |"source"
  |"decisions"
  |"decision"
  |"thread"
  |"threads"
  |"guidance"
  |"capture"
  |"message"
  |"question"
  |"change"
  |"notice";
/** Safe direct link carried by a unified card descriptor for link-only fallback rendering. */
export type InlineCardLink={url:string;label:string};
/** Optional status pill carried by a unified card descriptor. */
export type InlineCardStatus={label:string;tone?:string};
/** Non-secret action intent metadata carried by a unified card descriptor. */
export type InlineCardAction={
  id:string;
  label:string;
  style?:"primary"|"secondary"|"danger";
  operation:string;
  arguments?:Record<string,unknown>;
  needs?:string;
  allowed?:boolean;
};
/** A new GitHub repository the person asked Chief for (`source_repositories_new`): the card offers GitHub's new-repository page, with the name filled in when they gave one. */
export type NewGitHubRepository={name?:string;owner?:string};
export type InlineCard={
  kind:InlineCardKind;
  projectId?:string;
  provider?:string;
  sourceReady?:boolean;
  ourGitCreationAvailable?:boolean;
  openPicker?:boolean;
  newRepository?:NewGitHubRepository;
  title?:string;
  status?:InlineCardStatus;
  draw?:"act"|"open"|"live";
  summary?:string;
  link?:InlineCardLink;
  data?:Record<string,unknown>;
  actions?:InlineCardAction[];
};
/** Where the latest card goes: in the reply `assistantId`, else after the message `precedingId`
 * (null: first). `revision` counts card results, so a new one reads again. */
export type PlacedCard=InlineCard&{assistantId?:string;precedingId:string|null;revision:number};
const INLINE_CARD_KINDS=new Set<string>([
  "github","source","decisions","decision","thread","threads","guidance","capture","message","question","change","notice",
]);
/** Chief's Source tools (`intelligence::source`) drew the GitHub card before results carried
 * `card`; stored conversations from then still show it. */
const LEGACY_CARD_TOOLS=new Map<string,InlineCardKind>([["source_readiness","github"],["source_repositories_list","github"],["source_repositories_select","github"],["source_repositories_new","github"]]);
const nonEmpty=(value:unknown)=>typeof value==="string"&&value.trim()?value:undefined;
const optionalBool=(value:unknown)=>typeof value==="boolean"?value:undefined;
export const isSafeCardUrl=(url:unknown):url is string=>{
  if(typeof url!=="string")return false;
  const trimmed=url.trim();
  if(!trimmed||/[\u0000-\u001f\u007f]/.test(trimmed))return false;
  if(trimmed.startsWith("https://")||trimmed.startsWith("http://")||trimmed.startsWith("#"))return true;
  if(trimmed.startsWith("/")&&!trimmed.startsWith("//")&&!trimmed.startsWith("/\\"))return true;
  return false;
};
const safeCardLinkOf=(value:any):InlineCardLink|undefined=>{
  if(!value||typeof value!=="object")return undefined;
  const url=nonEmpty(value.url)?.trim();
  if(!isSafeCardUrl(url))return undefined;
  const label=nonEmpty(value.label)?.trim()??"Open in Hamster";
  return {url,label};
};
const newRepositoryOf=(value:any):NewGitHubRepository|undefined=>{
  if(!value||typeof value!=="object")return undefined;
  const name=nonEmpty(value.name),owner=nonEmpty(value.owner);
  return {...(name?{name}:{}),...(owner?{owner}:{})};
};
const cardStatusOf=(value:any):InlineCardStatus|undefined=>{
  if(!value||typeof value!=="object")return undefined;
  const label=nonEmpty(value.label)?.trim();
  if(!label)return undefined;
  const tone=nonEmpty(value.tone)?.trim();
  return tone?{label,tone}:{label};
};
const cardDrawOf=(value:unknown):InlineCard["draw"]=>
  value==="act"||value==="open"||value==="live"?value:undefined;
const cardDataOf=(value:unknown):Record<string,unknown>|undefined=>
  value&&typeof value==="object"&&!Array.isArray(value)?value as Record<string,unknown>:undefined;
const cardActionsOf=(value:unknown):InlineCardAction[]|undefined=>{
  if(!Array.isArray(value))return undefined;
  const actions:InlineCardAction[]=[];
  for(const item of value){
    if(!item||typeof item!=="object")continue;
    const id=nonEmpty((item as any).id)?.trim();
    const label=nonEmpty((item as any).label)?.trim();
    const operation=nonEmpty((item as any).operation)?.trim();
    if(!id||!label||!operation)continue;
    const rawStyle=(item as any).style;
    const style=rawStyle==="primary"||rawStyle==="secondary"||rawStyle==="danger"?rawStyle:undefined;
    const args=cardDataOf((item as any).arguments);
    const needs=nonEmpty((item as any).needs)?.trim();
    const allowed=optionalBool((item as any).allowed);
    actions.push({id,label,operation,...(style?{style}:{}),...(args?{arguments:args}:{}),...(needs?{needs}:{}),...(allowed!==undefined?{allowed}:{})});
  }
  return actions.length>0?actions:undefined;
};
/** The card a tool result declares in `output.card`, else the one its tool drew before. */
export function inlineCardOf(result:any):InlineCard|null {
  const output=result?.output;
  const declared=output?.card;
  const kind:InlineCardKind|undefined=INLINE_CARD_KINDS.has(declared?.kind)?declared.kind:LEGACY_CARD_TOOLS.get(result?.toolName);
  if(!kind)return null;
  if(kind==="github"||kind==="source"){
    const newRepository=newRepositoryOf(declared?.newRepository);
    const openPicker=optionalBool(declared?.openPicker);
    return {kind,projectId:nonEmpty(declared?.projectId)??nonEmpty(output?.projectId),provider:nonEmpty(output?.provider),sourceReady:optionalBool(output?.sourceReady),ourGitCreationAvailable:optionalBool(declared?.ourGitCreationAvailable)??optionalBool(output?.ourGitCreationAvailable),...(openPicker!==undefined?{openPicker}:{}),...(newRepository?{newRepository}:{})};
  }
  const title=nonEmpty(declared?.title);
  const status=cardStatusOf(declared?.status);
  const draw=cardDrawOf(declared?.draw);
  const summary=nonEmpty(declared?.summary);
  const link=safeCardLinkOf(declared?.link);
  const data=cardDataOf(declared?.data);
  const actions=cardActionsOf(declared?.actions);
  if(!link&&!summary)return null;
  return {kind,...(title?{title}:{}),...(status?{status}:{}),...(draw?{draw}:{}),...(summary?{summary}:{}),...(link?{link}:{}),...(data?{data}:{}),...(actions?{actions}:{})};
}
/** A card the hint at Send showed before Chief's turn; `baseRevision` is the placed card's
 * revision and `baseReplies` the count of Chief's replies with text at that Send. */
export type EarlyCard=InlineCard&{baseRevision:number;baseReplies:number};
/** Chief's replies with text so far; an early card records it at Send. */
export function chiefReplyCount(messages:AgentMessage[]):number {
  return messages.filter(message=>message.role==="assistant"&&message.text.trim()).length;
}
/** Whether the early card stands alone: it is up and Chief has not replied since the Send, so no
 * progress or workspace line shows under it. */
export function earlyCardQuiet(early:EarlyCard|null,messages:AgentMessage[]):boolean {
  return !!early&&chiefReplyCount(messages)<=early.baseReplies;
}
export type InlineCardView={slot:"early";card:InlineCard;revision:number}|{slot:"placed";card:PlacedCard;revision:number};
/** The one card on screen, and where. While an early card is up it holds the single slot after
 * the conversation, and a newer card from Chief's turn only changes that slot's props, so the
 * card never remounts or doubles; without one, the latest placed card shows at its own place. */
export function inlineCardView(early:EarlyCard|null,placed:PlacedCard|null):InlineCardView|null {
  if(!early)return placed?{slot:"placed",card:placed,revision:placed.revision}:null;
  if(placed&&placed.revision>early.baseRevision){
    return {slot:"early",card:{kind:placed.kind,projectId:placed.projectId??early.projectId,provider:placed.provider,sourceReady:placed.sourceReady,ourGitCreationAvailable:placed.ourGitCreationAvailable,...(placed.openPicker!==undefined?{openPicker:placed.openPicker}:{}),...(placed.newRepository?{newRepository:placed.newRepository}:{}),...(placed.title?{title:placed.title}:{}),...(placed.status?{status:placed.status}:{}),...(placed.draw?{draw:placed.draw}:{}),...(placed.summary?{summary:placed.summary}:{}),...(placed.link?{link:placed.link}:{}),...(placed.data?{data:placed.data}:{}),...(placed.actions?{actions:placed.actions}:{})},revision:placed.revision};
  }
  return {slot:"early",card:{kind:early.kind,projectId:early.projectId,ourGitCreationAvailable:early.ourGitCreationAvailable,...(early.openPicker!==undefined?{openPicker:early.openPicker}:{}),...(early.newRepository?{newRepository:early.newRepository}:{}),...(early.title?{title:early.title}:{}),...(early.status?{status:early.status}:{}),...(early.draw?{draw:early.draw}:{}),...(early.summary?{summary:early.summary}:{}),...(early.link?{link:early.link}:{}),...(early.data?{data:early.data}:{}),...(early.actions?{actions:early.actions}:{})},revision:early.baseRevision};
}
/** An earlier turn whose inline card has moved to a later turn or the early slot. */
export type CardReceipt={kind:InlineCardKind;provider?:string;assistantId?:string;precedingId:string|null};
function cardReceiptKey(receipt:CardReceipt):string {
  return `${receipt.kind}\0${receipt.assistantId??""}\0${receipt.precedingId??""}`;
}
function dedupeCardReceipts(receipts:CardReceipt[]):CardReceipt[] {
  const byKey=new Map<string,CardReceipt>();
  for(const receipt of receipts)byKey.set(cardReceiptKey(receipt),receipt);
  return [...byKey.values()];
}
/** Earlier turns whose inline card moved to a later turn (or to the early slot at Send). */
export function movedInlineCards(early:EarlyCard|null,placed:PlacedCard|null,previous:CardReceipt[]):CardReceipt[] {
  if(!placed)return [];
  if(early&&placed.revision<=early.baseRevision){
    return dedupeCardReceipts([...previous,{kind:placed.kind,...(placed.provider?{provider:placed.provider}:{}),assistantId:placed.assistantId,precedingId:placed.precedingId}]);
  }
  return dedupeCardReceipts(previous);
}
/** Whether an early card that answers now still shows: no card result arrived since the Send
 * (`baseRevision`); otherwise Chief's own card is already up. */
export function earlyCardFits(baseRevision:number,placed:PlacedCard|null):boolean {
  return (placed?.revision??0)===baseRevision;
}
/** A prototype created by Chief's `create_prototype` tool, validated for inline rendering. */
export type ChiefMedia={mediaId:string;kind:"html";caption:string;url:string;previewUrl?:string};
const MEDIA_UUID=/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
function chiefMediaOf(result:any):ChiefMedia|null {
  if(!result||result.toolName!=="create_prototype"||result.isError===true)return null;
  const output=result.output;
  if(!output||typeof output!=="object"||output.error)return null;
  const mediaId=typeof output.mediaId==="string"?output.mediaId.trim():"";
  if(!MEDIA_UUID.test(mediaId))return null;
  const caption=typeof output.caption==="string"?output.caption.trim():"";
  if(!caption)return null;
  const expectedPath=`/api/v1/media/${mediaId}`;
  const rawUrl=typeof output.url==="string"?output.url.trim():"";
  if(!rawUrl)return null;
  let validUrl=false;
  if(rawUrl===expectedPath){
    validUrl=true;
  }else if(rawUrl.startsWith("https://")||rawUrl.startsWith("http://")){
    try{
      const parsed=new URL(rawUrl);
      const origin=typeof globalThis.location?.origin==="string"&&globalThis.location.origin&&globalThis.location.origin!=="null"?globalThis.location.origin:null;
      validUrl=parsed.pathname===expectedPath&&(!origin||parsed.origin===origin);
    }catch{validUrl=false;}
  }
  if(!validUrl)return null;
  const previewPath=`${expectedPath}/preview`;
  const rawPreview=typeof output.previewUrl==="string"?output.previewUrl.trim():"";
  const hasPreview=Boolean(rawPreview&&(rawPreview===previewPath||((rawPreview.startsWith("https://")||rawPreview.startsWith("http://"))&&(()=>{try{const parsed=new URL(rawPreview);const origin=typeof globalThis.location?.origin==="string"&&globalThis.location.origin&&globalThis.location.origin!=="null"?globalThis.location.origin:null;return parsed.pathname===previewPath&&(!origin||parsed.origin===origin);}catch{return false;}})())));
  return {mediaId,kind:"html",caption,url:expectedPath,...(hasPreview?{previewUrl:previewPath}:{})};
}

export function projectAgentConversation(events:any[]):{messages:AgentMessage[];threadAnchors:Map<string,string[]>;orphanThreadAnchors:Map<string|null,string[]>;mediaAnchors:Map<string,ChiefMedia[]>;orphanMediaAnchors:Map<string|null,ChiefMedia[]>;inlineCard:PlacedCard|null;previousInlineCards:CardReceipt[]}{
  const messages=new Map<string,AgentMessage>();
  const models=new Map<string,AgentModel>();
  const seen=new Set<string>();
  type Turn={assistantId?:string;hasVisibleReply:boolean;hasUserMessage:boolean;hasCard:boolean;hasInputRequest:boolean;sawEmptyMessage:boolean;failed:boolean;cancelled:boolean;threadIds:Set<string>;mediaItems:ChiefMedia[];precedingId:string|null};
  const emptyTurn=(preceding:string|null):Turn=>({hasVisibleReply:false,hasUserMessage:false,hasCard:false,hasInputRequest:false,sawEmptyMessage:false,failed:false,cancelled:false,threadIds:new Set(),mediaItems:[],precedingId:preceding});
  const sessions=new Map<string,Map<string,Turn>>();
  const createdTurns:Turn[]=[];
  const mediaTurns:Turn[]=[];
  const cardTurns:Array<{turn:Turn;precedingId:string|null;card:InlineCard;revision:number}>=[];
  let cardResults=0;
  let precedingId:string|null=null;
  let session="";let generation=0;
  const dropTransientThreadsCard=(targetTurn:Turn|undefined)=>{
    let idx=-1;
    for(let i=cardTurns.length-1;i>=0;i--){
      const entry=cardTurns[i];
      if(entry.card.kind!=="threads")continue;
      if(targetTurn?entry.turn===targetTurn:entry.precedingId===precedingId){idx=i;break;}
    }
    if(idx>=0){
      cardTurns.splice(idx,1);
      if(targetTurn)targetTurn.hasCard=false;
    }
  };
  for(const event of events){
    if(event.$eve)continue;
    if(event.meta?.id){if(seen.has(event.meta.id))continue;seen.add(event.meta.id);}
    const data=event.data||{};
    if(event.type==="session.started")session=data.sessionId||`generation:${++generation}`;
    const turnId=typeof data.turnId==="string"&&data.turnId.trim()?data.turnId:undefined;
    let turn:Turn|undefined;
    if(turnId!==undefined){
      let turns=sessions.get(session);
      if(!turns){turns=new Map();sessions.set(session,turns);}
      turn=turns.get(turnId);
      if(!turn){turn=emptyTurn(null);turns.set(turnId,turn);}
    }
    const threadId=data.result?.output?.threadId;
    if(event.type==="action.result"&&data.result?.toolName==="create_thread"&&typeof threadId==="string"&&threadId.trim()){
      const creation=turn??emptyTurn(precedingId);
      if(!creation.threadIds.size){creation.precedingId=precedingId;createdTurns.push(creation);}
      creation.threadIds.add(threadId);
    }
    const chiefMedia=event.type==="action.result"?chiefMediaOf(data.result):null;
    if(chiefMedia){
      const owner=turn??emptyTurn(precedingId);
      if(!owner.mediaItems.length){
        if(!owner.threadIds.size)owner.precedingId=precedingId;
        mediaTurns.push(owner);
      }
      const existing=owner.mediaItems.findIndex(item=>item.mediaId===chiefMedia.mediaId);
      if(existing>=0)owner.mediaItems[existing]=chiefMedia;
      else owner.mediaItems.push(chiefMedia);
    }
    // A `threads` list card is a transient read-list lookup: if any subsequent non-housekeeping
    // tool call runs after it in the same turn (including another empty `threads` lookup), that
    // earlier thread list was an intermediate research or pre-flight check and must not trail the reply.
    const toolName=typeof data.result?.toolName==="string"?data.result.toolName:"";
    if(event.type==="action.result"&&toolName!=="clock"&&toolName!=="load_skill"){
      dropTransientThreadsCard(turn);
    }
    const card=event.type==="action.result"?inlineCardOf(data.result):null;
    if(card){
      cardResults++;
      if(turn)turn.hasCard=true;
      const owner=turn??emptyTurn(precedingId);
      const existing=turn?cardTurns.findIndex(entry=>entry.turn===turn):-1;
      if(existing>=0){
        const prior=cardTurns.splice(existing,1)[0];
        // Preserve a named new-repository target from an earlier Source result in the same turn
        // when a follow-up result (e.g. listing repositories with openPicker) omits it.
        const mergedCard=prior.card.kind===card.kind&&prior.card.newRepository&&!card.newRepository
          ? {...card,newRepository:prior.card.newRepository}
          : card;
        cardTurns.push({turn:owner,precedingId:prior.precedingId,card:mergedCard,revision:cardResults});
      }else{
        cardTurns.push({turn:owner,precedingId,card,revision:cardResults});
      }
    }
    const assistantId=`${session}:${data.turnId}:assistant:${data.stepIndex??0}`;
    if(event.type==="step.started"){
      const model=modelReference(data.modelId);
      if(model){
        models.set(assistantId,model);
        const previous=messages.get(assistantId);
        if(previous)messages.set(assistantId,{...previous,model});
      }
    }
    if(event.type === "message.received" && !data.kind){
      const id=`${event.meta?.id||`${data.turnId}:${data.sequence}`}:user`;
      if(!messages.has(id))precedingId=id;
      if(turn)turn.hasUserMessage=true;
      messages.set(id,{id,role:"user",author:data.authorName,text:data.message||"",at:event.meta?.at});
    }
    if(event.type === "message.appended" || event.type === "message.completed"){
      const id=assistantId;
      const previous=messages.get(id);
      const text=event.type === "message.completed" ? data.message || previous?.text || "" : `${previous?.text||""}${data.messageDelta||""}`;
      if(text.trim()){
        if(!previous){precedingId=id;if(turn)turn.assistantId=id;}
        if(turn)turn.hasVisibleReply=true;
        messages.set(id,{id,role:"assistant",text,model:models.get(id),at:previous?.at??event.meta?.at});
      }else if(event.type==="message.completed"&&turn){
        turn.sawEmptyMessage=true;
      }
    }
    if(event.type==="input.requested"||event.type==="authorization.required"){
      if(turn)turn.hasInputRequest=true;
      dropTransientThreadsCard(turn);
    }
    if(event.type==="turn.failed"&&turn){
      turn.failed=true;
    }
    if(event.type==="turn.cancelled"){
      if(turn)turn.cancelled=true;
      const id=`${session}:${turnId??event.meta?.id??"cancelled"}:status:cancelled`;
      if(!messages.has(id)){
        precedingId=id;
        messages.set(id,{id,role:"status",text:CANCELLED_TURN_LABEL,at:event.meta?.at});
      }
    }
    if(event.type==="turn.completed"&&turn&&!turn.hasVisibleReply&&!turn.failed&&!turn.cancelled&&!turn.hasInputRequest&&turn.threadIds.size===0&&turn.mediaItems.length===0&&!turn.hasCard&&(turn.hasUserMessage||turn.sawEmptyMessage)){
      const id=`${session}:${turnId}:status:empty`;
      if(!messages.has(id)){
        precedingId=id;
        messages.set(id,{id,role:"status",text:EMPTY_TURN_LABEL,at:event.meta?.at});
      }
    }
  }
  const threadAnchors=new Map<string,string[]>();
  const orphanThreadAnchors=new Map<string|null,string[]>();
  for(const turn of createdTurns){
    const threadIds=(turn.assistantId?threadAnchors.get(turn.assistantId):orphanThreadAnchors.get(turn.precedingId))??[];
    for(const threadId of turn.threadIds)if(!threadIds.includes(threadId))threadIds.push(threadId);
    if(turn.assistantId)threadAnchors.set(turn.assistantId,threadIds);
    else orphanThreadAnchors.set(turn.precedingId,threadIds);
  }
  const mediaAnchors=new Map<string,ChiefMedia[]>();
  const orphanMediaAnchors=new Map<string|null,ChiefMedia[]>();
  for(const turn of mediaTurns){
    const list=(turn.assistantId?mediaAnchors.get(turn.assistantId):orphanMediaAnchors.get(turn.precedingId))??[];
    for(const item of turn.mediaItems){
      const idx=list.findIndex(known=>known.mediaId===item.mediaId);
      if(idx>=0)list[idx]=item;
      else list.push(item);
    }
    if(turn.assistantId)mediaAnchors.set(turn.assistantId,list);
    else orphanMediaAnchors.set(turn.precedingId,list);
  }
  const latest=cardTurns.at(-1);
  const inlineCard=latest?{...latest.card,assistantId:latest.turn.assistantId,precedingId:latest.precedingId,revision:latest.revision}:null;
  const latestKey=inlineCard?cardReceiptKey(inlineCard):null;
  const previousInlineCards:CardReceipt[]=dedupeCardReceipts(
    cardTurns.slice(0,-1).map(entry=>({kind:entry.card.kind,...(entry.card.provider?{provider:entry.card.provider}:{}),assistantId:entry.turn.assistantId,precedingId:entry.precedingId})),
  ).filter(receipt=>cardReceiptKey(receipt)!==latestKey);
  return {messages:[...messages.values()],threadAnchors,orphanThreadAnchors,mediaAnchors,orphanMediaAnchors,inlineCard,previousInlineCards};
}
export function agentMessages(events:any[]):AgentMessage[]{
  return projectAgentConversation(events).messages;
}

export type AgentStreamCursor = { sessionId: string; nextIndex: number };

// A stream index only has meaning within the session that produced the snapshot.
export function agentStreamStart(cursor: AgentStreamCursor | null, sessionId?: string): number {
  return cursor && cursor.sessionId === sessionId ? cursor.nextIndex : 0;
}
