import { useCallback, useEffect, useState } from "react";
import { ApiError, apiSession, operationId, post, request } from "./api";
import { createVisibilityPoller } from "./visibility-poll.mjs";
import { failedReadOutcome, userMessage } from "./api-errors.mjs";

export type NativeInputOption = {
  id:string;label:string;description?:string;style?:"primary"|"danger"|"default";
};
export type NativeInput = {
  id:string;inputEventId?:string;inputRequestId:string;title?:string;prompt:string;kind:string;display?:string;allowFreeform?:boolean;
  /** The question's one line, optional details and the links Chief gave. */
  question?:string;details?:string;links?:{label:string;url:string}[];
  options?:NativeInputOption[];state:string;operationId?:string|null;held?:boolean;canReply:boolean;unavailableReason?:string;
  action?:{toolName?:string;input?:unknown;kind?:string};targetId?:string;targetVersion?:number;respondentId?:string;
  nativeRequest?:{action?:{toolName?:string;input?:unknown;kind?:string}};
};
export type IntelligenceRecord = {id:string;kind:string;title:string;body?:string;version:number;parentId?:string|null;data?:Record<string,any>;evidence?:{id:string;sourceId:string;sourceVersion:number;body:string;stale?:boolean}[]};
/** Whether a thread's page can follow the agent of the conversation `id` now, and, while it cannot,
 * how far Studio's stored copy goes (`<generation>.<index>`). */
export type PageAgent = {id:string;live:boolean;storedThrough:string|null};
/** `agent` is there only for a conversation that a thread shows. */
export type IntelligencePresentation = {inputs:NativeInput[];records:IntelligenceRecord[];agent?:PageAgent};
const empty = ():IntelligencePresentation=>({inputs:[],records:[]});
export function useIntelligence(orgId:string,resourceId?:string,conversationId?:string,{active=true,poll=true}={}) {
  // `loaded`: a read answered for these arguments, so empty states describe a presentation that loaded. A failed read follows
  // `failedReadOutcome` (none of these reads is the person's): a refusal replaces the presentation with its reason; with
  // nothing loaded the reason shows; over a loaded presentation it says nothing and keeps it.
  // `starting`: the error is a 503, so Chief's workspace is starting, waking or not started yet, not a failure.
  const [state,setState]=useState<{value:IntelligencePresentation;loaded:boolean;error:string;starting:boolean}>(()=>({value:empty(),loaded:false,error:"",starting:false}));
  const [revision,setRevision]=useState(0);
  const refresh=useCallback(()=>setRevision(current=>current+1),[]);
  useEffect(()=>{
    setState({value:empty(),loaded:false,error:"",starting:false});
  },[orgId,resourceId,conversationId,active]);
  useEffect(()=>{
    if(!orgId||!active)return;
    const params=new URLSearchParams({orgId});
    if(resourceId)params.set("resourceId",resourceId);
    if(conversationId)params.set("conversationId",conversationId);
    let recoveryAttempts=0;
    let recoveryTimer:number|undefined;
    const clearRecovery=()=>{
      if(recoveryTimer!==undefined){window.clearTimeout(recoveryTimer);recoveryTimer=undefined;}
    };
    const poller=createVisibilityPoller({
      intervalMs:3000,
      poll,
      immediate:true,
      onHide:clearRecovery,
      run:async(signal)=>{
        clearRecovery();
        try {
          const result=await request<IntelligencePresentation>(`/api/v1/intelligence/presentation?${params}`,{signal});
          if(signal.aborted)return;
          const next={...empty(),...result};
          setState(current=>{
            const unchanged=JSON.stringify(current.value)===JSON.stringify(next);
            if(unchanged&&current.loaded&&current.error==="")return current;
            return {value:unchanged?current.value:next,loaded:true,error:"",starting:false};
          });
          recoveryAttempts=0;
        }
        catch(cause){
          if(signal.aborted)return;
          if(cause instanceof ApiError&&cause.status===503&&cause.code==="agent_session_starting"){
            setState(current=>current.error===""?current:{...current,error:""});
            recoveryAttempts++;
            if(!document.hidden){
              recoveryTimer=window.setTimeout(()=>{recoveryTimer=undefined;poller.trigger();},Math.min(recoveryAttempts,5)*1000);
            }
            return;
          }
          setState(current=>{
            const outcome=failedReadOutcome(cause,{shown:current.loaded,started:false});
            const starting=cause instanceof ApiError&&cause.status===503;
            return outcome==="refused"?{value:empty(),loaded:false,error:userMessage(cause),starting}:outcome==="in-place"?{...current,error:userMessage(cause),starting}:current;
          });
          // A 503 says Chief's workspace is still starting, waking or recovering. Read again until
          // it answers, so its status line goes away when the workspace has started, also where
          // nothing else asks for this read again (`poll: false`).
          if(cause instanceof ApiError&&cause.status===503&&!document.hidden){
            recoveryAttempts++;
            recoveryTimer=window.setTimeout(()=>{recoveryTimer=undefined;poller.trigger();},Math.min(recoveryAttempts,5)*1000);
          }
        }
      },
    });
    return()=>{clearRecovery();poller.stop();};
  },[orgId,resourceId,conversationId,active,poll,revision]);
  return {...state.value,error:state.error,starting:state.starting,loaded:state.loaded,refresh};
}
export type PendingOperation<T=unknown>={operationId:string;value:T};
const pendingOperations=new Map<string,PendingOperation<any>>();
function operationKey(identity:string){return `studio:${apiSession()?.user.id}:operation:${identity}`;}
export function pendingOperation<T>(identity:string):PendingOperation<T>|null {
  const cached=pendingOperations.get(operationKey(identity));if(cached)return cached;
  try {const saved=JSON.parse(sessionStorage.getItem(operationKey(identity))||"null");return saved&&typeof saved.operationId==="string"?saved:null;}catch{return null;}
}
export function clearOperation(identity:string){pendingOperations.delete(operationKey(identity));try{sessionStorage.removeItem(operationKey(identity));}catch{}}
export function reserveOperation<T>(identity:string,value:T):PendingOperation<T> {
  const previous=pendingOperation<T>(identity);
  if(previous){if(JSON.stringify(previous.value)!==JSON.stringify(value))throw new Error("Retry the pending action with its original content.");return previous;}
  const next={operationId:operationId(),value};pendingOperations.set(operationKey(identity),next);try{sessionStorage.setItem(operationKey(identity),JSON.stringify(next));}catch{}return next;
}
export async function durableAction<T>(identity:string,value:T,send:(operation:PendingOperation<T>)=>Promise<any>) {
  const pending=reserveOperation(identity,value);
  try {const result=await send(pending);clearOperation(identity);return result;}
  catch(cause){if(cause instanceof ApiError&&cause.status<500&&cause.status!==409)clearOperation(identity);throw cause;}
}
export function intelligenceOperation(orgId:string,resourceId:string,capability:string,args:Record<string,unknown>) {
  return post("/api/v1/intelligence/operations",{orgId,resourceId,capability,arguments:args});
}
