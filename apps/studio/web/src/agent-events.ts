/** Project only Adam's authoritative message events; ignore tool/control envelopes. */
export type AgentModel = {provider?:string;modelId:string};
export type AgentMessage = {id:string;role:string;author?:string;text:string;model?:AgentModel};

/** The runtime records its provider/model reference, including the outer router. */
function modelReference(value:unknown):AgentModel|undefined {
  if(typeof value!=="string"||!value||value==="dynamic"||value.length>512||/[\u0000-\u001f\u007f]/.test(value))return;
  const split=value.indexOf('/');
  if(split<1)return {modelId:value};
  const provider=value.slice(0,split);
  const labels:Record<string,string>={openrouter:"OpenRouter",tuara:"Tuara",openai:"OpenAI",anthropic:"Anthropic",codex:"Codex",google:"Google"};
  return {provider:labels[provider]??provider,modelId:value.slice(split+1)};
}
export function agentMessages(events:any[]):AgentMessage[]{
  const messages=new Map<string,AgentMessage>();
  const models=new Map<string,AgentModel>();
  const seen=new Set<string>();
  let session="";let generation=0;
  for(const event of events){
    if(event.$eve)continue;
    if(event.meta?.id){if(seen.has(event.meta.id))continue;seen.add(event.meta.id);}
    const data=event.data||{};
    if(event.type==="session.started")session=data.sessionId||`generation:${++generation}`;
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
      messages.set(id,{id,role:"user",author:data.authorName,text:data.message||""});
    }
    if(event.type === "message.appended" || event.type === "message.completed"){
      const id=assistantId;
      const previous=messages.get(id);
      const text=event.type === "message.completed" ? data.message || previous?.text || "" : `${previous?.text||""}${data.messageDelta||""}`;
      if(text)messages.set(id,{id,role:"assistant",text,model:models.get(id)});
    }
  }
  return [...messages.values()];
}
