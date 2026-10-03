import { useEffect, useState } from "react";
import { request, consumeNdjson } from "./api";
import { agentMessages, type AgentMessage } from "./agent-events";

export function useAgentConversation(id?:string){
 const [messages,setMessages]=useState<AgentMessage[]>([]);
 const [error,setError]=useState("");
 useEffect(()=>{
  setMessages([]);setError("");if(!id)return;
  let disposed=false;let streaming=false;let events:any[]=[];
  const controller=new AbortController();
  const load=async()=>{
   try{
    const conversation=await request(`/api/v1/conversations/${id}`,{signal:controller.signal});
    if(disposed)return;
    const incoming=conversation.events||[];
    if(incoming.length>=events.length){events=incoming;setMessages(agentMessages(events));}
    if(conversation.agentSessionId&&!streaming){
     streaming=true;
     void consumeNdjson(`/api/v1/conversations/${id}/stream?startIndex=${events.length}`,event=>{
      if(!event.$eve){events=[...events,event];setMessages(agentMessages(events));}
      if(["turn.failed","session.failed"].includes(event.type))setError(event.data?.message||"Agent execution failed.");
     },controller.signal).catch(cause=>{if(!disposed&&cause.name!=="AbortError")setError(cause.message);}).finally(()=>{streaming=false;});
    }
   }catch(cause){if(!disposed)setError((cause as Error).message);}
  };
  void load();const timer=window.setInterval(()=>void load(),3000);
  return()=>{disposed=true;controller.abort();window.clearInterval(timer);};
 },[id]);
 return {messages,error};
}
