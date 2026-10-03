// Real PostgreSQL + Yjs interoperability smoke. Explicit isolated-loopback identities only.
// Run with FOUNDRY_SMOKE_TOKEN inherited from the private candidate environment.
import assert from "node:assert/strict";
import {randomUUID} from "node:crypto";
import WebSocket from "ws";
import * as Y from "yjs";
import * as sync from "y-protocols/sync";
import * as encoding from "lib0/encoding";
import * as decoding from "lib0/decoding";
const base=process.env.FOUNDRY_SMOKE_BASE||"http://127.0.0.1:17310";
const origin=process.env.FOUNDRY_PUBLIC_ORIGIN||"http://foundry.localhost:17310";
const token=process.env.FOUNDRY_SMOKE_TOKEN;
assert(token,"Set FOUNDRY_SMOKE_TOKEN for the isolated candidate.");
async function request(actor,path,payload){
 const response=await fetch(base+path,{method:payload===undefined?"GET":"POST",headers:{Host:new URL(origin).host,Origin:origin,...(actor?{Cookie:actor.cookie,"X-Foundry-CSRF":actor.session.csrfToken}:{}),"Content-Type":"application/json"},body:payload===undefined?undefined:JSON.stringify(payload)});
 if(!response.ok)throw new Error(`${path}: ${response.status} ${await response.text()}`);
 return response.json();
}
async function identity(name,existingIdentity){
 const identifier=existingIdentity||`docs-${name}-${randomUUID()}`;
 const response=await fetch(base+"/auth/smoke",{method:"POST",headers:{Host:new URL(origin).host,Origin:origin,"Content-Type":"application/json","X-Foundry-Smoke-Token":token},body:JSON.stringify({identity:identifier,name})});
 assert(response.ok,await response.text());const cookie=response.headers.getSetCookie().find(value=>value.includes("foundry-session-")).split(";")[0];
 const actor={cookie,session:{},identifier};actor.session=await request(actor,"/auth/session");return actor;
}
const sleep=(ms)=>new Promise(r=>setTimeout(r,ms));
async function waitFor(test,message){for(let i=0;i<150;i++){if(test())return;await sleep(100)}throw new Error(message)}
async function client(actor,id){
 const grant=await request(actor,`/api/v1/documents/${id}/connection`,{});
 const url=new URL(grant.url,base);url.protocol="ws:";
 const socket=new WebSocket(url,{headers:{Host:new URL(origin).host,Origin:origin,Cookie:actor.cookie}});
 const doc=new Y.Doc();let ready=false,saved=false,closed=false;
 const send=(encoder)=>{if(socket.readyState===WebSocket.OPEN)socket.send(encoding.toUint8Array(encoder))};
 doc.on("update",(update,source)=>{if(source===socket)return;saved=false;const e=encoding.createEncoder();encoding.writeVarUint(e,0);sync.writeUpdate(e,update);send(e)});
 socket.on("open",()=>{const e=encoding.createEncoder();encoding.writeVarUint(e,0);sync.writeSyncStep1(e,doc);send(e)});
 socket.on("message",(bytes)=>{
  const d=decoding.createDecoder(new Uint8Array(bytes));const tag=decoding.readVarUint(d);
  if(tag===0){const e=encoding.createEncoder();encoding.writeVarUint(e,0);sync.readSyncMessage(d,e,doc,socket);if(encoding.length(e)>1)send(e);if(bytes[1]===1)ready=true;}
  if(tag===127){const persisted=Y.decodeStateVector(decoding.readVarUint8Array(d));saved=[...Y.decodeStateVector(Y.encodeStateVector(doc))].every(([id,clock])=>(persisted.get(id)||0)>=clock)}
 });
 socket.on("error",(error)=>console.error("Document socket error:",error.message));socket.on("close",()=>{closed=true});
 await waitFor(()=>ready,"Document initial sync timed out");
 return {doc,socket,get saved(){return saved},get closed(){return closed}};
}
function plain(doc){return doc.getXmlFragment("default").toString()}
function text(doc){return doc.getXmlFragment("default").get(0).get(0)}
if(process.env.DOC_SMOKE_RESTORE_ID){
 const actor=await identity("Alice",process.env.DOC_SMOKE_RESTORE_ACTOR);
 const projection=await request(actor,`/api/v1/documents/${process.env.DOC_SMOKE_RESTORE_ID}`);
 assert(projection.sequence>=72);assert(projection.body.includes("Alice ")&&projection.body.includes("Bob ")&&projection.body.includes("Initial 🐹"));
 const restored=await client(actor,projection.id);
 assert(plain(restored.doc).includes(".".repeat(70)));restored.socket.close();restored.doc.destroy();
 console.log(JSON.stringify({ok:true,documentId:projection.id,checks:["server restart restored PostgreSQL compaction+updates"]}));
 process.exit(0);
}
const alice=await identity("Alice"),bob=await identity("Bob");
const org=alice.session.organizations[0].id;
await request(alice,`/api/v1/admin/organizations/${org}/members/${bob.session.user.id}`,{active:true,kind:"member"});
const thread=await request(alice,"/api/v1/threads",{orgId:org,idea:"Durable collaboration 🐹",threadKind:"work",operationId:randomUUID()});
await request(alice,`/api/v1/threads/${thread.id}/commands`,{operationId:randomUUID(),action:"add_participant",payload:{userId:bob.session.user.id}});
const initial={type:"doc",content:[
 {type:"paragraph",content:[{type:"text",text:"Initial 🐹",marks:[{type:"bold"}]}]},
 {type:"table",content:[{type:"tableRow",content:[{type:"tableHeader",content:[{type:"paragraph",content:[{type:"text",text:"Header"}]}]},{type:"tableHeader",content:[{type:"paragraph",content:[{type:"text",text:"Second"}]}]}]}]},
 {type:"taskList",content:[{type:"taskItem",attrs:{checked:false},content:[{type:"paragraph",content:[{type:"text",text:"Task"}]}]}]},
]};
const document=await request(alice,"/api/v1/documents",{orgId:org,parentId:thread.id,title:"Collaborative smoke",body:"Initial 🐹",document:initial});
const a=await client(alice,document.id),b=await client(bob,document.id);
assert.equal(plain(a.doc),plain(b.doc));assert(plain(a.doc).includes("Initial 🐹"));
assert(plain(a.doc).includes("<table>")&&plain(a.doc).includes("<tasklist>"));
// Two clients edit without waiting for one another's acknowledgement.
text(a.doc).insert(0,"Alice ");text(b.doc).insert(0,"Bob ");
await waitFor(()=>a.saved&&b.saved&&plain(a.doc)===plain(b.doc),"Concurrent clients did not converge durably");
assert(plain(a.doc).includes("Alice ")&&plain(a.doc).includes("Bob "));
const checkpoint=await request(alice,`/api/v1/documents/${document.id}/checkpoints`,{});
const frozen=await request(alice,`/api/v1/documents/${document.id}/checkpoints/${checkpoint.id}`);
assert(frozen.body.includes("Alice ")&&frozen.body.includes("Bob "));
assert.equal(frozen.document.content[1].type,"table");assert.equal(frozen.document.content[2].type,"taskList");
for(let i=0;i<70;i++){text(a.doc).insert(0,".");await waitFor(()=>a.saved,"Update did not persist");}
const frozenAgain=await request(alice,`/api/v1/documents/${document.id}/checkpoints/${checkpoint.id}`);
assert.equal(frozenAgain.body,frozen.body,"Checkpoint changed after subsequent edits");
a.socket.close();await waitFor(()=>a.closed,"Socket did not close");const restarted=await client(alice,document.id);
assert.equal(plain(restarted.doc),plain(b.doc),"Reload did not restore compacted document");
await request(alice,`/api/v1/threads/${thread.id}/commands`,{operationId:randomUUID(),action:"remove_participant",payload:{userId:bob.session.user.id}});
await waitFor(()=>b.closed,"Revoked editor connection remained open");
const denied=await fetch(base+`/api/v1/documents/${document.id}`,{headers:{Host:new URL(origin).host,Origin:origin,Cookie:bob.cookie}});assert.equal(denied.status,403);
restarted.socket.close();a.doc.destroy();b.doc.destroy();restarted.doc.destroy();
console.log(JSON.stringify({ok:true,documentId:document.id,checkpointId:checkpoint.id,actorIdentity:alice.identifier,checks:["two-user Yjs convergence","UTF-16 initialization","durable ack","immutable checkpoint","70-update compaction","reload catchup","live revocation","revoked HTTP denial"]}));
