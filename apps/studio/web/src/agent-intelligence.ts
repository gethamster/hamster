import { useCallback, useEffect, useRef, useState } from "react";
import { ApiError, apiSession, operationId, post, request } from "./api";
import { singleFlight } from "./single-flight.mjs";
import { userMessage } from "./api-errors.mjs";

export type NativeInput = {
  id:string;inputRequestId:string;title?:string;prompt:string;kind:string;display?:string;allowFreeform?:boolean;
  options?:{id:string;label:string;description?:string}[];state:string;canReply:boolean;unavailableReason?:string;
  action?:{toolName?:string;input?:unknown;kind?:string};targetId?:string;targetVersion?:number;respondentId?:string;
  nativeRequest?:{action?:{toolName?:string;input?:unknown;kind?:string}};
};
export type IntelligenceRecord = {id:string;kind:string;title:string;body?:string;version:number;parentId?:string|null;data?:Record<string,any>;evidence?:{id:string;sourceId:string;sourceVersion:number;body:string;stale?:boolean}[]};
export type IntelligencePresentation = {inputs:NativeInput[];records:IntelligenceRecord[]};
const empty = ():IntelligencePresentation=>({inputs:[],records:[]});
export function useIntelligence(orgId:string,resourceId?:string,conversationId?:string,{active=true,poll=true}={}) {
  const [value,setValue]=useState<IntelligencePresentation>(empty);
  const [error,setError]=useState("");
  // Empty states describe a presentation that loaded; a load that failed before any answered reports `error` instead.
  const [loaded,setLoaded]=useState(false);
  // Whether a read answered for these arguments; a later failed read keeps that value and says nothing.
  const shown=useRef(false);
  const [revision,setRevision]=useState(0);
  const refresh=useCallback(()=>setRevision(current=>current+1),[]);
  useEffect(()=>{
    setValue(empty());setError("");setLoaded(false);shown.current=false;
  },[orgId,resourceId,conversationId,active]);
  useEffect(()=>{
    if(!orgId||!active)return;
    const abort=new AbortController();
    const params=new URLSearchParams({orgId});
    if(resourceId)params.set("resourceId",resourceId);
    if(conversationId)params.set("conversationId",conversationId);
    let recoveryAttempts=0;
    let recoveryTimer:number|undefined;
    const load=singleFlight(async()=>{
      window.clearTimeout(recoveryTimer);
      try {const result=await request<IntelligencePresentation>(`/api/v1/intelligence/presentation?${params}`,{signal:abort.signal});if(!abort.signal.aborted){const next={...empty(),...result};setValue(previous=>JSON.stringify(previous)===JSON.stringify(next)?previous:next);setError("");setLoaded(true);shown.current=true;recoveryAttempts=0;}}
      catch(cause){
        if(abort.signal.aborted)return;
        if(cause instanceof ApiError&&cause.status===503&&cause.code==="agent_session_starting"){
          setError("");
          recoveryAttempts++;
          recoveryTimer=window.setTimeout(()=>void load(),Math.min(recoveryAttempts,5)*1000);
          return;
        }
        if(!shown.current)setError(userMessage(cause));
      }
    });
    void load();const timer=poll?window.setInterval(()=>{if(!document.hidden)void load();},3000):undefined;
    return()=>{abort.abort();window.clearInterval(timer);window.clearTimeout(recoveryTimer);};
  },[orgId,resourceId,conversationId,active,poll,revision]);
  return {...value,error,loaded,refresh};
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
