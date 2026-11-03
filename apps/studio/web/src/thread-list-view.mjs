import { parentThreadIds, threadKind } from './thread-hierarchy.mjs';
export const THREAD_LIST_PREFERENCE_KEY='studio.thread-list';
const key=THREAD_LIST_PREFERENCE_KEY;
const validType = type => Array.isArray(type) ? type.every(value => ['goal','initiative','work'].includes(value)) : ['all','goal','initiative','work'].includes(type);
const valid=value=>value && ['list','tree'].includes(value.view) && validType(value.type);
export function readThreadListPreference(storage) {
 try { const value=JSON.parse((typeof storage === "function" ? storage() : storage).getItem(key)); return valid(value)?value:{view:'list',type:'all'}; }
 catch { return {view:'list',type:'all'}; }
}
export function saveThreadListPreference(storage,value) {
 if(!valid(value)) return false;
 try { (typeof storage === "function" ? storage() : storage).setItem(key,JSON.stringify(value)); return true; } catch { return false; }
}
export function projectThreadList(rows,view,type,visibleIds=new Set(rows.map(row=>row.id))) {
 const types=Array.isArray(type)?type:type==='all'?[]:[type];
 const matches=row=>visibleIds.has(row.id) && (!types.length || row.id===row.ownerId && types.includes(threadKind(row)));
 if(view!=='tree') return rows.filter(matches).map(row=>({row,depth:0,key:row.id}));
 const ids=new Set(rows.map(row=>row.id));
 const parents=row=>row.id===row.ownerId?parentThreadIds(row):row.parentId?[row.parentId]:[];
 const walk=(row,path=[])=>{
   if(path.includes(row.id)) return [];
   const next=[...path,row.id];
   const children=rows.filter(child=>parents(child).includes(row.id)).flatMap(child=>walk(child,next));
   return matches(row) || children.length ? [{row,depth:path.length,key:JSON.stringify(next),context:!matches(row)},...children] : [];
 };
 return rows.filter(row=>!parents(row).some(id=>ids.has(id))).flatMap(row=>walk(row));
}
