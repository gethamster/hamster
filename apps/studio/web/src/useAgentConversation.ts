import { useEffect, useState } from "react";
import { request, consumeNdjson } from "./api";
import { agentMessages, appendAgentEvent, mergeAgentHistory, agentStreamStart, STOPPED_TURN, type AgentStreamCursor, type AgentMessage } from "./agent-events";
import { singleFlight } from "./single-flight.mjs";
import { isAccessRefusal, userMessage } from "./api-errors.mjs";
import { agentFailureReason } from "./agent-delivery.mjs";

/** The thread's agent conversation. `failedTurn` is the sentence of a turn that failed on the live
 * stream (a coded refusal's sentence, else the fixed line; never the event's `message`),
 * until the next turn starts. A refused read or stream (401, 403, 404) replaces the
 * messages with `refusal` and stops reading. Any other failed read or stream shows nothing: the
 * 3 s read retries, and the messages already shown stay. */
export function useAgentConversation(id?:string){
 const [messages,setMessages]=useState<AgentMessage[]>([]);
 const [failedTurn,setFailedTurn]=useState("");
 const [refusal,setRefusal]=useState("");
 useEffect(()=>{
  setMessages([]);setFailedTurn("");setRefusal("");if(!id)return;
  let disposed=false;let streaming=false;let events:any[]=[];
  const controller=new AbortController();
  const stop=()=>{disposed=true;controller.abort();window.clearInterval(timer);};
  const failed=(cause:unknown)=>{
   if(disposed||!isAccessRefusal(cause))return;
   stop();setMessages([]);setFailedTurn("");setRefusal(userMessage(cause));
  };
  let streamCursor:AgentStreamCursor|null=null;
  const publish=()=>setMessages(agentMessages(events));
  const load=singleFlight(async()=>{
   try{
    const conversation=await request(`/api/v1/conversations/${id}`,{signal:controller.signal});
    if(disposed)return;
    const incoming=conversation.events||[];
    const snapshotCursor=conversation.streamCursor as AgentStreamCursor|undefined;
    if(snapshotCursor&&(streamCursor?.sessionId!==snapshotCursor.sessionId||snapshotCursor.nextIndex>streamCursor.nextIndex))streamCursor=snapshotCursor;
    const merged=mergeAgentHistory(events,incoming);if(merged!==events){events=merged;publish();}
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
 return {messages,failedTurn,refusal};
}
