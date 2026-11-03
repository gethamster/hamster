/** Project only Adam's authoritative message events; ignore tool/control envelopes. */
export type AgentMessage = {id:string;role:string;author?:string;text:string;at?:string};
export function agentMessages(events:any[]):AgentMessage[]{
  const messages=new Map<string,AgentMessage>();
  const seen=new Set<string>();
  for(const event of events){
    if(event.$eve)continue;
    if(event.meta?.id){if(seen.has(event.meta.id))continue;seen.add(event.meta.id);}
    const data=event.data||{};
    if(event.type === "message.received" && !data.kind){
      const id=`${event.meta?.id||`${data.turnId}:${data.sequence}`}:user`;
      messages.set(id,{id,role:"user",author:data.authorName,text:data.message||"",at:event.meta?.at});
    }
    if(event.type === "message.appended" || event.type === "message.completed"){
      const id=`${data.turnId}:assistant:${data.stepIndex||0}`;
      const previous=messages.get(id);
      const text=event.type === "message.completed" ? data.message || previous?.text || "" : `${previous?.text||""}${data.messageDelta||""}`;
      if(text)messages.set(id,{id,role:"assistant",text,at:previous?.at??event.meta?.at});
    }
  }
  return [...messages.values()];
}
