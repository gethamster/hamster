import { useEffect, useState } from "react";
import { request, consumeNdjson } from "./api";
import { agentMessages, appendAgentEvent, mergeAgentHistory, type AgentMessage } from "./agent-events";

export function useAgentConversation(id?:string){
 const [messages,setMessages]=useState<AgentMessage[]>([]);
 const [error,setError]=useState("");
 useEffect(()=>{
  setMessages([]);setError("");if(!id)return;
  let disposed=false;let streaming=false;let loading=false;let events:any[]=[];
  const controller=new AbortController();
  const load=async()=>{
   if(loading)return;loading=true;try{
    const conversation=await request(`/api/v1/conversations/${id}`,{signal:controller.signal});
    if(disposed)return;
    const incoming=conversation.events||[];
    const merged=mergeAgentHistory(events,incoming);if(merged!==events){events=merged;setMessages(agentMessages(events));}
    if(conversation.agentSessionId&&!streaming){
     streaming=true;
     void consumeNdjson(`/api/v1/conversations/${id}/stream?startIndex=0`,event=>{
      if(disposed)return;
      const next=appendAgentEvent(events,event);if(next!==events){events=next;setMessages(agentMessages(events));}
      if(["turn.failed","session.failed"].includes(event.type))setError(event.data?.message||"Agent execution failed.");
     },controller.signal).catch(cause=>{if(!disposed&&cause.name!=="AbortError")setError(cause.message);}).finally(()=>{streaming=false;});
    }
   }catch(cause){if(!disposed)setError((cause as Error).message);}finally{loading=false;}
  };
  void load();const timer=window.setInterval(()=>void load(),3000);
  return()=>{disposed=true;controller.abort();window.clearInterval(timer);};
 },[id]);
 return {messages,error};
}
