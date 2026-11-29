import { useEffect, useRef, useState } from "react";
import { request, consumeNdjson, apiSession } from "./api";
import { tabCache } from "./tab-cache.mjs";
import { agentMessages, appendAgentEvent, mergeAgentHistory, eventKey, agentStreamStart, STOPPED_TURN, CONVERSATION_SLOT, type AgentStreamCursor, type AgentMessage } from "./agent-events";
import { singleFlight } from "./single-flight.mjs";
import { isAccessRefusal, userMessage } from "./api-errors.mjs";
import { agentFailureReason } from "./agent-delivery.mjs";

/** The thread's agent conversation. `failedTurn` is the sentence of a turn that failed on the live
 * stream (its typed failure's sentence and error id, never the event's `message`),
 * until the next turn starts. A refused read or stream (401, 403, 404) replaces the
 * messages with `refusal` and stops reading. Any other failed read or stream shows nothing: the
 * 3 s read retries, and the messages already shown stay. */
export function useAgentConversation(id?:string){
 const [messages,setMessages]=useState<AgentMessage[]>([]);
 const [loaded,setLoaded]=useState(false);
 const [failedTurn,setFailedTurn]=useState("");
 const [refusal,setRefusal]=useState("");
 // Cursor of the older stored page, when Studio's history holds more than one page.
 const [before,setBefore]=useState("");
 const cursor=useRef("");cursor.current=before;
 const loadOlder=useRef<()=>Promise<void>>(async()=>{});
 useEffect(()=>{
  // The conversation this tab last showed appears at once on reload; the first read replaces it.
  const userId=apiSession()?.user.id;const tab=userId?tabCache(userId):null;
  const cached=id&&tab?tab.read<AgentMessage[]>(CONVERSATION_SLOT,id)??[]:[];
  setMessages(cached);setLoaded(cached.length>0);setFailedTurn("");setRefusal("");setBefore("");if(!id)return;
  let disposed=false;let streaming=false;let events:any[]=[];let older:any[]=[];
  const controller=new AbortController();
  const stop=()=>{disposed=true;controller.abort();window.clearInterval(timer);};
  const failed=(cause:unknown)=>{
   if(disposed||!isAccessRefusal(cause))return;
   stop();tab?.forget(CONVERSATION_SLOT,id);setMessages([]);setLoaded(true);setFailedTurn("");setRefusal(userMessage(cause));
  };
  let streamCursor:AgentStreamCursor|null=null;
  // `keep`: the 3 s reads keep the messages for reload; stream events do not, so a fast stream
  // does not serialize the whole conversation on every event.
  const publish=(keep=false)=>{
   const known=new Set(events.map(eventKey));const next=agentMessages([...older.filter(event=>!known.has(eventKey(event))),...events]);
   setMessages(next);if(keep)tab?.write(CONVERSATION_SLOT,id,next);
  };
  let read=false;
  loadOlder.current=async()=>{
   if(!cursor.current)return;
   const page=await request(`/api/v1/conversations/${id}?before=${encodeURIComponent(cursor.current)}`,{signal:controller.signal});
   if(disposed)return;
   older=mergeAgentHistory(older,page.events||[]);setBefore(page.before||"");publish();
  };
  const load=singleFlight(async()=>{
   try{
    const conversation=await request(`/api/v1/conversations/${id}`,{signal:controller.signal});
    if(disposed)return;
    const incoming=conversation.events||[];
    const snapshotCursor=conversation.streamCursor as AgentStreamCursor|undefined;
    if(snapshotCursor&&(streamCursor?.sessionId!==snapshotCursor.sessionId||snapshotCursor.nextIndex>streamCursor.nextIndex))streamCursor=snapshotCursor;
    if(older.length===0&&conversation.before)setBefore(conversation.before);
    // The first read always publishes, so it replaces the kept copy even when it holds no events.
    const merged=mergeAgentHistory(events,incoming);if(merged!==events||!read){events=merged;read=true;setLoaded(true);publish(true);}
    if(conversation.agentSessionId&&!streaming){
     streaming=true;
     const sessionId=conversation.agentSessionId;
     let nextIndex=agentStreamStart(streamCursor,sessionId);
     const query=new URLSearchParams({startIndex:String(nextIndex),sessionId});
     void consumeNdjson(`/api/v1/conversations/${id}/stream?${query}`,event=>{
      if(disposed||event.$eve)return;
      nextIndex++;
      if(!streamCursor||streamCursor.sessionId!==sessionId||nextIndex>streamCursor.nextIndex)streamCursor={sessionId,nextIndex};
      const next=appendAgentEvent(events,event);if(next!==events){events=next;publish();}
      if(["turn.failed","session.failed"].includes(event.type))setFailedTurn(agentFailureReason(event)??STOPPED_TURN);
      else if(event.type==="turn.started")setFailedTurn("");
     },controller.signal).catch(failed).finally(()=>{streaming=false;});
    }
   }catch(cause){failed(cause);}
  });
  void load();const timer=window.setInterval(()=>void load(),3000);
  return stop;
 },[id]);
 return {messages,loaded,failedTurn,refusal,hasOlder:before!=="",loadOlder:()=>loadOlder.current()};
}
