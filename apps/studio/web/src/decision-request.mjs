import { withinTextLimit } from './text-limit.mjs';
import { PRODUCT_NAME } from './product-name.mjs';
export const validDecisionId = value => typeof value === 'string' && /^[\da-f]{8}-[\da-f]{4}-[\da-f]{4}-[\da-f]{4}-[\da-f]{12}$/i.test(value);
const text = value => typeof value === 'string' && value.length > 0 && value.length <= 10000;
export function parseDecisionRequest(value, id) {
  if (!value || !validDecisionId(id) || value.id !== id || !text(value.respondentId) || !['review','accept','release'].includes(value.action) || !['pending','approved','admitted','completed','declined','expired','rejected'].includes(value.state) || typeof value.canRespond !== 'boolean' || !value.payload || typeof value.payload !== 'object' || Array.isArray(value.payload) || (value.receipt !== null && (typeof value.receipt !== 'object' || Array.isArray(value.receipt)))) throw Error('This decision request is unavailable.');
  const p=value.payload;
  if (value.action==='review' && (!text(p.artifactId) || !Number.isSafeInteger(p.version) || p.version<0 || !['approved','changes_requested'].includes(p.decision) || (p.comment != null && (typeof p.comment !== 'string' || !withinTextLimit(p.comment) || p.comment.includes('\0'))))) throw Error('The requested revision is unavailable.');
  if(value.action==='review' && p.decision==='changes_requested' && !p.comment?.trim()) throw Error('The requested review comment is unavailable.');
  if(value.expiresAt != null && (typeof value.expiresAt !== 'string' || !/^\d{4}-\d\d-\d\dT.*(?:Z|[+-]\d\d:\d\d)$/.test(value.expiresAt) || !Number.isFinite(Date.parse(value.expiresAt)))) throw Error('The request expiration is unavailable.');
  if (value.action==='accept' && !['commit','validationId','previewId','artifactDigest'].every(k=>text(p[k]))) throw Error('The requested acceptance evidence is unavailable.');
  if (value.action==='release' && !text(p.acceptanceOperationId)) throw Error('The requested acceptance is unavailable.');
  return value;
}
export function decisionDetails(value) {
 const p=value.payload;
 return value.action==='review' ? [['Artifact',p.artifactId],['Revision',String(p.version)],['Review decision',p.decision],...(p.comment ? [['Comment',p.comment]] : [])] : value.action==='accept' ? [['Commit',p.commit],['Validation',p.validationId],['Preview',p.previewId],['Artifact digest',p.artifactDigest]] : [['Acceptance operation',p.acceptanceOperationId]];
}
export const mayRespond=(value,userId)=>value.state==='pending' && value.canRespond && value.respondentId===userId;
export function responseIdentity(existing,decision,createId) {
 const body=existing || {operationId:createId(),decision};
 if (!validResponseOperation(body.operationId) || !['approve','decline'].includes(body.decision)) throw Error(`${PRODUCT_NAME} can’t read the saved response.`);
 return {operationId:body.operationId,decision:body.decision};
}
export const responseFinished = view => ['completed','declined','expired','rejected'].includes(view.state) || (['approved','admitted'].includes(view.state) && Boolean(view.receipt));
export const approvalLabel = view => view.action==='review' ? (view.payload.decision==='changes_requested' ? 'Request changes' : 'Approve review') : view.action==='accept' ? 'Accept delivery' : 'Approve release';
export async function reconcileResponse(send, read) {
 let failure=null;
 try { await send(); } catch(error) { failure=error; }
 try { return {value:await read(), failure}; } catch(error) { throw failure || error; }
}
// Only fields in this presentation contract leave the frozen owner witness.
export function approvalEvidence(view) {
 const evidence=view.canonicalEvidence;
 if(view.action==='review') {
  const d=evidence?.document;
  if(!d || d.id!==view.payload.artifactId || d.version!==view.payload.version || !text(d.title) || typeof d.body!=='string' || d.body.length>2_000_000) return {ready:false,details:[],document:null};
  return {ready:true,details:[],document:{id:d.id,title:d.title,version:d.version,body:d.body}};
 }
 const r=evidence?.revision;
 if(!r || typeof r.commit!=='string' || !/^[a-f\d]{40}$/i.test(r.commit) || !['validationId','previewId','artifactDigest'].every(k=>typeof r[k]==='string' && r[k].trim() && r[k].length<=256 && !r[k].includes('\0'))) return {ready:false,details:[],document:null};
 if(view.action==='accept' && ['commit','validationId','previewId','artifactDigest'].some(k=>r[k]!==view.payload[k])) return {ready:false,details:[],document:null};
 const details=[['Commit',r.commit],['Validation',r.validationId],['Preview',r.previewId],['Artifact digest',r.artifactDigest]];
 for(const [key,label] of [['expectedMainHead','Expected main head'],['validatedTreeSha','Validated tree']]) {
  if(r[key]!=null) {
   if(typeof r[key]!=='string' || !/^[a-f\d]{40}$/i.test(r[key])) return {ready:false,details:[],document:null};
   details.push([label,r[key]]);
  }
 }
 return {ready:true,details,document:null};
}
export const validResponseOperation = value => typeof value==='string' && /^[A-Za-z0-9:_.-]{1,128}$/.test(value);
export function resumeResponse(view,userId,saved) {
 if(view.respondentId!==userId || view.canResume!==true || !['approved','admitted'].includes(view.state) || responseFinished(view) || !validResponseOperation(view.responseOperationId) || !['approve','decline'].includes(view.humanDecision)) return null;
 const original={operationId:view.responseOperationId,decision:view.humanDecision};
 if(saved && (saved.operationId!==original.operationId || saved.decision!==original.decision)) throw Error('The saved response conflicts with the recorded decision.');
 return original;
}
