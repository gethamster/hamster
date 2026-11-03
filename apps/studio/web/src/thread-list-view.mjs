import { threadKind } from './thread-hierarchy.mjs';
export const THREAD_LIST_PREFERENCE_KEY='studio.thread-list';
const key=THREAD_LIST_PREFERENCE_KEY;
const validType = type => Array.isArray(type) ? type.every(value => ['goal','initiative','work'].includes(value)) : ['all','goal','initiative','work'].includes(type);
export function readThreadListPreference(storage) {
 try {
  const value=JSON.parse((typeof storage === "function" ? storage() : storage).getItem(key));
  return value && ['list','tree'].includes(value.view) && validType(value.type) ? {view:'list',type:value.type} : {view:'list',type:'all'};
 } catch { return {view:'list',type:'all'}; }
}
export function saveThreadListPreference(storage,value) {
 if(value?.view!=='list' || !validType(value.type)) return false;
 try { (typeof storage === "function" ? storage() : storage).setItem(key,JSON.stringify(value)); return true; } catch { return false; }
}
export function projectThreadList(rows,type,visibleIds=new Set(rows.map(row=>row.id))) {
 const types=Array.isArray(type)?type:type==='all'?[]:[type];
 return rows.filter(row=>visibleIds.has(row.id) && (!types.length || row.id===row.ownerId && types.includes(threadKind(row))))
  .map(row=>({row,key:row.id}));
}
