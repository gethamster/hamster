import { useEffect, useRef, useState } from "react";
import { request, consumeNdjson, apiSession } from "./api";
import { tabCache } from "./tab-cache.mjs";
import { agentMessages, mergeAgentHistory, eventKey, agentStreamStart, STOPPED_TURN, CONVERSATION_SLOT, type AgentMessage } from "./agent-events";
import { isAccessRefusal, userMessage } from "./api-errors.mjs";
import { agentFailureReason, failureSentence, latestTurnFailure } from "./agent-delivery.mjs";
import { startAgentConversation } from "./agent-conversation-poll.mjs";
import type { PageAgent } from "./agent-intelligence";
import type { RefusedKey } from "./components/FailedTurn";

/** The thread's agent conversation. `failedTurn` is the sentence of a turn that failed on the live
 * stream (its typed failure's sentence and error id, never the event's `message`),
 * until the next turn starts; `refusedKey` is set when that turn's key was refused. A refused read or stream (401, 403, 404) replaces the
 * messages with `refusal` and stops reading. Any other failed read or stream shows nothing: the
 * 3 s read retries, and the messages already shown stay. `agent` is what the thread page's own
 * repeated read says about an agent: while that one sleeps, this reads no more than it must.
 * `expectMessage` is called before a message is sent to this conversation, and what it returns
 * once Chief took it, so its answer shows without waiting for the next repeated read. */
export function useAgentConversation(id?:string,agent?:PageAgent){
 const [messages,setMessages]=useState<AgentMessage[]>([]);
 const [loaded,setLoaded]=useState(false);
 const [failedTurn,setFailedTurn]=useState("");
 const [failedReason,setFailedReason]=useState("");
 const [refusedKey,setRefusedKey]=useState<RefusedKey|undefined>();
 const [refusal,setRefusal]=useState("");
 // Cursor of the older stored page, when Studio's history holds more than one page.
 const [before,setBefore]=useState("");
 const cursor=useRef("");cursor.current=before;
 const loadOlder=useRef<()=>Promise<void>>(async()=>{});
 const session=useRef<ReturnType<typeof startAgentConversation>|null>(null);
 useEffect(()=>{
  // The conversation this tab last showed appears at once on reload; the first read replaces it.
  const userId=apiSession()?.user.id;const tab=userId?tabCache(userId):null;
  const cached=id&&tab?tab.read<AgentMessage[]>(CONVERSATION_SLOT,id)??[]:[];
  setMessages(cached);setLoaded(cached.length>0);setFailedTurn("");setFailedReason("");setRefusedKey(undefined);setRefusal("");setBefore("");if(!id)return;
  const started=startAgentConversation({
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
   onFailedTurn:(sentence:string,code="",refused?:RefusedKey)=>{setFailedTurn(sentence);setFailedReason(code);setRefusedKey(refused);},
   onRefusal:setRefusal,
   onForgetCache:()=>tab?.forget(CONVERSATION_SLOT,id),
  });
  session.current=started;
  loadOlder.current=()=>started.loadOlder(cursor.current);
  return ()=>{session.current=null;started.stop();};
 },[id]);
 // After the effect above, so a new conversation is told too. Another conversation's agent says nothing here.
 const known=agent&&agent.id===id?agent:undefined;
 useEffect(()=>{session.current?.setAgent(known);},[id,known?.live,known?.storedThrough]);
 const expectMessage=():(()=>void)=>session.current?.expectMessage()??(()=>{});
 return {messages,loaded,failedTurn,failedReason,refusedKey,refusal,hasOlder:before!=="",loadOlder:()=>loadOlder.current(),expectMessage};
}
