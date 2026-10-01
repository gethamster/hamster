export const stages = ['Discovery', 'Delivery', 'Sandboxes', 'Releases', 'Signals'];
const seeds = [
 ['SYS-187','Improve onboarding handoff','platform',1,58,false],
 ['SYS-186','Reduce search response time','experience',2,72,false],
 ['SYS-185','Workspace access policies','security',3,34,true],
 ['SYS-184','Repository context refresh','platform',0,63,false],
 ['SYS-183','Delivery event subscriptions','integrations',4,82,false],
 ['SYS-182','Preview environment cleanup','infrastructure',2,29,false],
];
export function initialState(environment='foundry') {
 return {environment,tick:0,selected:'SYS-187',completed:24,work:seeds.map(([id,title,owner,stage,progress,blocked])=>({id,title,owner,stage,progress,blocked})),events:[
 {id:'initial-1',tick:0,component:'Sandboxes',message:'SYS-186 · preview environment ready'},
 {id:'initial-2',tick:0,component:'Releases',message:'SYS-185 · waiting for canary evidence'},
 {id:'initial-3',tick:0,component:'Delivery',message:'SYS-187 · implementation in progress'},
 ]};
}
export function advance(state) {
 const tick=state.tick+1; let events=[...state.events]; let completed=state.completed;
 const work=state.work.map((item,index)=>{
  if(item.blocked)return item;
  const progress=item.progress+3+(index%3);
  if(progress<100)return {...item,progress};
  const stage=(item.stage+1)%stages.length;
  if(stage===0)completed++;
  events=[{id:`${tick}-${item.id}`,tick,component:stages[stage],message:`${item.id} · ${stage===0?'verification complete; next demo cycle':`entered ${stages[stage].toLowerCase()}`}`},...events];
  return {...item,stage,progress:0};
 });
 return {...state,tick,work,completed,events:events.slice(0,8)};
}
export function selectWork(state,id){return state.work.some(w=>w.id===id)?{...state,selected:id}:state;}
export function setEnvironment(state,environment){return ['foundry','local'].includes(environment)?initialState(environment):state;}
