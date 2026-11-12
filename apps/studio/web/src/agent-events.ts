import { THREAD_ACTIVITY_FRESHNESS_MS } from "./thread-activity.mjs";

export const AGENT_WORKING_LABEL='Working on it…';
type ChiefSession={terminal:boolean;active:Set<string>;completed:Set<string>;stage:string};
export type ChiefResponseObservation={sessionId?:string;sessions:Map<string,ChiefSession>};
export type ChiefResponseContact={down:boolean;receivedAt:number|null;accessStatus:number|null};
type ChiefEvent={type?:string;$eve?:unknown;data?:{sessionId?:unknown;turnId?:unknown}|null};
function runtimeId(value:unknown):value is string {
  return typeof value==="string"&&!!value.trim();
}
/** Runtime identities and terminal facts, independent of local message admission. */
export function observeChiefResponse(events:ChiefEvent[],previous?:ChiefResponseObservation,sessionId?:string|null):ChiefResponseObservation {
  const sessions=new Map(previous?.sessions);
  const hasSessionBoundary=events.some(event=>!event.$eve&&event.type==="session.started");
  let session=hasSessionBoundary?undefined:runtimeId(sessionId)?sessionId:previous?.sessionId;
  for(const event of events){
    if(event.$eve||typeof event.type!=="string")continue;
    const data=event.data||{};
    if(event.type==="session.started"){
      session=runtimeId(data.sessionId)?data.sessionId:undefined;
    }else if(runtimeId(data.sessionId))session=data.sessionId;
    else if(data.sessionId!==undefined)continue;
    if(!session)continue;
    let value=sessions.get(session);
    if(!value){value={terminal:false,active:new Set(),completed:new Set(),stage:AGENT_WORKING_LABEL};sessions.set(session,value);}
    else if(value===previous?.sessions.get(session)){
      value={...value,active:new Set(value.active),completed:new Set(value.completed)};sessions.set(session,value);
    }
    if(["session.completed","session.failed","session.cancelled"].includes(event.type)){
      value.terminal=true;value.active.clear();continue;
    }
    if(!runtimeId(data.turnId))continue;
    if(["turn.completed","turn.failed","turn.cancelled"].includes(event.type)){
      value.completed.add(data.turnId);value.active.delete(data.turnId);continue;
    }
    if(value.terminal||value.completed.has(data.turnId))continue;
    if(event.type==="turn.started"){value.active.add(data.turnId);value.stage=AGENT_WORKING_LABEL;}
    if(!value.active.has(data.turnId))continue;
    if(["reasoning.appended","reasoning.completed"].includes(event.type))value.stage="Thinking…";
    if(["step.started","message.appended","message.completed"].includes(event.type))value.stage=AGENT_WORKING_LABEL;
  }
  return {sessionId:sessionId===null?undefined:runtimeId(sessionId)?sessionId:session,sessions};
}
export function chiefResponsePresentation(observation:ChiefResponseObservation,contact:ChiefResponseContact,now:number):{working:boolean;reconnecting:boolean;label:string} {
  const session=observation.sessionId?observation.sessions.get(observation.sessionId):undefined;
  const working=![401,403,404].includes(contact.accessStatus??0)&&!!session&&!session.terminal&&session.active.size>0;
  const reconnecting=working&&contact.down&&(contact.receivedAt===null||now-contact.receivedAt>=THREAD_ACTIVITY_FRESHNESS_MS);
  return {working:working&&!reconnecting,reconnecting,label:session?.stage||AGENT_WORKING_LABEL};
}

/** Project only Adam's authoritative message events; ignore tool/control envelopes. */
export type AgentModel = {provider?:string;modelId:string};
export type AgentMessage = {id:string;role:string;author?:string;text:string;model?:AgentModel;at?:string};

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
  return events.some(event=>event.type==="message.received"&&!event.data?.kind&&event.data?.message===pending.text&&!seen.has(eventKey(event)));
}
export function agentResponsePending(events:any[],pending?:PendingMessage):boolean {
  let session="";const active=new Set<string>();
  for(const event of events){
    if(event.$eve)continue;
    const data=event.data||{};
    if(event.type==="session.started"){session=data.sessionId||eventKey(event);active.clear();}
    const turn=`${session}:${data.turnId}`;
    if(event.type==="turn.started")active.add(turn);
    if(["turn.completed","turn.failed","turn.cancelled"].includes(event.type))active.delete(turn);
    if(["session.completed","session.failed","session.cancelled"].includes(event.type))active.clear();
  }
  return (!!pending&&!receivedPendingMessage(events,pending))||active.size>0;
}

/** Progress only: reasoning content stays out of the visible conversation. */
export function agentResponseStage(events:any[],pending?:PendingMessage):string {
  if(pending&&!receivedPendingMessage(events,pending))return AGENT_WORKING_LABEL;
  let stage=AGENT_WORKING_LABEL;
  for(const event of events){
    if(event.$eve)continue;
    if(['session.started','turn.started','message.received','step.started'].includes(event.type))stage=AGENT_WORKING_LABEL;
    if(['reasoning.appended','reasoning.completed'].includes(event.type))stage='Thinking…';
    if(['message.appended','message.completed'].includes(event.type)&&(event.data?.messageDelta||event.data?.message))stage='';
  }
  return stage;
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
export function projectAgentConversation(events:any[]):{messages:AgentMessage[];threadAnchors:Map<string,string[]>;orphanThreadAnchors:Map<string|null,string[]>}{
  const messages=new Map<string,AgentMessage>();
  const models=new Map<string,AgentModel>();
  const seen=new Set<string>();
  type Turn={assistantId?:string;threadIds:Set<string>;precedingId:string|null};
  const sessions=new Map<string,Map<string,Turn>>();
  const createdTurns:Turn[]=[];
  let precedingId:string|null=null;
  let session="";let generation=0;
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
      if(!turn){turn={threadIds:new Set(),precedingId:null};turns.set(turnId,turn);}
    }
    const threadId=data.result?.output?.threadId;
    if(event.type==="action.result"&&data.result?.toolName==="create_thread"&&typeof threadId==="string"&&threadId.trim()){
      const creation=turn??{threadIds:new Set<string>(),precedingId};
      if(!creation.threadIds.size){creation.precedingId=precedingId;createdTurns.push(creation);}
      creation.threadIds.add(threadId);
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
      messages.set(id,{id,role:"user",author:data.authorName,text:data.message||"",at:event.meta?.at});
    }
    if(event.type === "message.appended" || event.type === "message.completed"){
      const id=assistantId;
      const previous=messages.get(id);
      const text=event.type === "message.completed" ? data.message || previous?.text || "" : `${previous?.text||""}${data.messageDelta||""}`;
      if(text){
        if(!previous){precedingId=id;if(turn)turn.assistantId=id;}
        messages.set(id,{id,role:"assistant",text,model:models.get(id),at:previous?.at??event.meta?.at});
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
  return {messages:[...messages.values()],threadAnchors,orphanThreadAnchors};
}
export function agentMessages(events:any[]):AgentMessage[]{
  return projectAgentConversation(events).messages;
}

export type AgentStreamCursor = { sessionId: string; nextIndex: number };

// A stream index only has meaning within the session that produced the snapshot.
export function agentStreamStart(cursor: AgentStreamCursor | null, sessionId?: string): number {
  return cursor && cursor.sessionId === sessionId ? cursor.nextIndex : 0;
}
