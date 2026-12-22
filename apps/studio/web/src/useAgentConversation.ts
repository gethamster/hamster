import { useEffect, useRef, useState } from "react";
import { request, consumeNdjson, apiSession } from "./api";
import { tabCache } from "./tab-cache.mjs";
import { agentMessages, mergeAgentHistory, eventKey, agentStreamStart, STOPPED_TURN, CONVERSATION_SLOT, type AgentMessage } from "./agent-events";
import { isAccessRefusal, userMessage } from "./api-errors.mjs";
import { agentFailureReason, failureSentence, latestTurnFailure } from "./agent-delivery.mjs";
import { startAgentConversation } from "./agent-conversation-poll.mjs";

/** The thread's agent conversation. `failedTurn` is the sentence of a turn that failed on the live
 * stream (its typed failure's sentence and error id, never the event's `message`),
 * until the next turn starts. A refused read or stream (401, 403, 404) replaces the
 * messages with `refusal` and stops reading. Any other failed read or stream shows nothing: the
 * 3 s read retries, and the messages already shown stay. */
export function useAgentConversation(id?:string){
 const [messages,setMessages]=useState<AgentMessage[]>([]);
 const [loaded,setLoaded]=useState(false);
 const [failedTurn,setFailedTurn]=useState("");
 const [failedReason,setFailedReason]=useState("");
 const [refusal,setRefusal]=useState("");
 // Cursor of the older stored page, when Studio's history holds more than one page.
 const [before,setBefore]=useState("");
 const cursor=useRef("");cursor.current=before;
 const loadOlder=useRef<()=>Promise<void>>(async()=>{});
 useEffect(()=>{
  // The conversation this tab last showed appears at once on reload; the first read replaces it.
  const userId=apiSession()?.user.id;const tab=userId?tabCache(userId):null;
  const cached=id&&tab?tab.read<AgentMessage[]>(CONVERSATION_SLOT,id)??[]:[];
  setMessages(cached);setLoaded(cached.length>0);setFailedTurn("");setFailedReason("");setRefusal("");setBefore("");if(!id)return;
  const session=startAgentConversation({
   id,
   request,
   consumeNdjson,
   mergeAgentHistory,
   agentMessages,
   eventKey,
   agentStreamStart,
   agentFailureReason,
   latestTurnFailure,
   failureSentence,
   stoppedTurn:STOPPED_TURN,
   isAccessRefusal,
   userMessage,
   onMessages:(next:AgentMessage[],keep:boolean)=>{setMessages(next);if(keep)tab?.write(CONVERSATION_SLOT,id,next);},
   onLoaded:setLoaded,
   onBefore:setBefore,
   onFailedTurn:(sentence:string,code="")=>{setFailedTurn(sentence);setFailedReason(code);},
   onRefusal:setRefusal,
   onForgetCache:()=>tab?.forget(CONVERSATION_SLOT,id),
  });
  loadOlder.current=()=>session.loadOlder(cursor.current);
  return session.stop;
 },[id]);
 return {messages,loaded,failedTurn,failedReason,refusal,hasOlder:before!=="",loadOlder:()=>loadOlder.current()};
}
