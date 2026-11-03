import { memberName } from './member-name.mjs';
const policies = ['auto', 'hold', 'manual'];
const previewStates = ['preparing', 'ready', 'updating', 'failed'];
const releaseStates = ['awaiting-approval', 'held', 'ready', 'deploying', 'verifying', 'verified', 'recovery-required'];
const stamp = '2026-10-01T16:00:00.000Z';
const text = (value, fallback = '') => typeof value === 'string' ? value.trim().slice(0, 4000) : fallback;
const ownerFor = thread => thread.members?.find(member => member.role === 'owner')?.id || 'owner';
const personFor = (thread, id) => thread.members?.some(member => member.id === id) ? id : ownerFor(thread);
const version = (number, description, status = 'ready') => ({
  id: `v${number}`, number, description, at: stamp, commit: '',
  preview: {status, checks: [{id: 'acceptance', label: 'Acceptance checks', status: status === 'ready' ? 'passed' : status === 'failed' ? 'failed' : 'pending', evidence: status === 'ready' ? 'Calculator acceptance scenarios passed.' : status === 'failed' ? 'Decimal arithmetic returned an unexpected result.' : ''}]},
});
export function lifecycleFor(thread) {
  if (thread.lifecycle) return thread.lifecycle;
  const calculator = thread.id === 'DEMO-CALCULATOR';
  const current = Math.max(calculator ? 2 : 1, thread.revision || 1);
  const versions = calculator ? [version(1, 'Initial calculator', 'failed'), version(current, 'Corrected decimal arithmetic and keyboard input')] : [version(current, text(thread.brief, 'Initial version'), 'preparing')];
  if (!calculator && (thread.records?.prototypes?.some(item => item.revision === thread.revision) || ['prototype','review','released'].includes(thread.phase))) versions[0] = {...versions[0],preview:{status:'ready',checks:[{id:'preview-available',label:'Local preview available',status:'passed',evidence:'Existing local prototype snapshot.'}]}};
  const currentVersionId = versions.at(-1).id;
  const approval = thread.records?.approvals?.find(item => item.revision === thread.revision && item.status === 'approved');
  const signoffs = [...(approval?.signoffs || []), ...(thread.jobs?.signoffs || [])].filter(item => item.revision === thread.revision);
  const reviews = [...new Map(signoffs.map(item => [item.actor, {id:`imported-${currentVersionId}-${item.actor}`,versionId:currentVersionId,actorId:item.actor,decision:'approved',comment:'',at:item.at}])).values()];
  if (approval && !reviews.length) reviews.push({id:`imported-${currentVersionId}-${approval.approvedBy}`,versionId:currentVersionId,actorId:approval.approvedBy,decision:'approved',comment:'',at:approval.approvedAt});
  const released = thread.records?.releases?.some(item => item.revision === thread.revision);
  return {
    currentVersionId, versions,
    questions: calculator ? [{id:'calculator-decimals',versionId:'v1',text:'Should decimal results be rounded for display?',assigneeId:personFor(thread,thread.members?.find(member => member.name === 'Sam')?.id),status:'answered',answer:'Show up to ten decimal places without trailing zeros.',evidence:'0.1 + 0.2 showed a floating-point remainder.',at:stamp}] : [],
    reviews,
    findings: calculator ? [{id:'calculator-decimal-failure',versionId:'v1',stage:'preview',title:'Decimal results exposed floating-point precision',evidence:'0.1 + 0.2 displayed 0.30000000000000004.',status:'resolved',scope:'agreed',resolution:`Display rounding corrected in ${currentVersionId}; acceptance checks passed.`,at:stamp}] : [],
    release: {versionId:currentVersionId,policy:'auto',status:released ? 'verifying' : 'awaiting-approval',requiredReviewerIds:[...new Set([ownerFor(thread), ...(thread.members || []).filter(member => member.role === 'reviewer').map(member => member.id)])]},
    events: calculator ? [{id:'calculator-preview-failure',type:'preview/update',versionId:'v1',text:'Preview checks failed: decimal precision',at:stamp},{id:'calculator-preview-fixed',type:'finding/resolve',versionId:currentVersionId,text:'Decimal precision fixed and preview checks passed',at:'2026-10-01T16:05:00.000Z'}] : [],
  };
}
function inheritedDependencies(lifecycle) {
  const current = lifecycle.versions.find(item => item.id === lifecycle.currentVersionId);
  return {
    questionIds: [...new Set([...(current.dependencies?.questionIds || []), ...lifecycle.questions.filter(item => item.status === 'open').map(item => item.id)])],
    findingIds: [...new Set([...(current.dependencies?.findingIds || []), ...lifecycle.findings.filter(item => item.status !== 'resolved').map(item => item.id)])],
  };
}
function eligible(lifecycle) {
  const current = lifecycle.versions.find(item => item.id === lifecycle.currentVersionId);
  return current.preview.status === 'ready' && current.preview.checks.length > 0 && current.preview.checks.every(check => check.status === 'passed') &&
    !lifecycle.questions.some(item => (item.versionId === current.id || current.dependencies?.questionIds.includes(item.id)) && item.status === 'open') &&
    !lifecycle.findings.some(item => (item.versionId === current.id || current.dependencies?.findingIds.includes(item.id)) && item.status !== 'resolved') &&
    lifecycle.release.requiredReviewerIds.every(actorId => lifecycle.reviews.some(review => review.versionId === current.id && review.actorId === actorId && review.decision === 'approved'));
}
function reconcile(lifecycle) {
  if (['deploying','verifying','verified','recovery-required'].includes(lifecycle.release.status)) return lifecycle;
  const status = !eligible(lifecycle) ? 'awaiting-approval' : lifecycle.release.policy === 'hold' ? 'held' : lifecycle.release.policy === 'manual' ? 'ready' : 'deploying';
  return {...lifecycle,release:{...lifecycle.release,status}};
}
function requireItem(items, id) {
  const item = items.find(value => value.id === id);
  if (!item) throw new Error('This item is no longer available.');
  return item;
}
export function updateLifecycle(thread, action) {
  let lifecycle = lifecycleFor(thread);
  if (action.eventId && lifecycle.events.some(event => event.id === action.eventId)) return thread;
  if (lifecycle.events.length >= 1000) throw new Error('This thread has reached its lifecycle history limit.');
  const at = action.at || new Date().toISOString();
  if (!Number.isFinite(Date.parse(at))) throw new Error('Use a valid event time.');
  if (['release/deployed','release/verify'].includes(action.type) && action.versionId !== lifecycle.currentVersionId) throw new Error('Release receipts must identify the active version.');
  const affectedItem = ['question/answer','question/reassign'].includes(action.type) ? requireItem(lifecycle.questions,action.id) : ['finding/resolve','finding/fix'].includes(action.type) ? requireItem(lifecycle.findings,action.id) : null;
  const versionId = affectedItem?.versionId || action.versionId || lifecycle.currentVersionId;
  requireItem(lifecycle.versions, versionId);
  if (action.type.startsWith('release/') && versionId !== lifecycle.currentVersionId) throw new Error('This release event belongs to an older version.');
  if (['review/record','review/remove'].includes(action.type) && versionId === lifecycle.currentVersionId && ['deploying','verifying'].includes(lifecycle.release.status)) throw new Error('This version is being released. Revise it to request another review.');
  const id = action.id || crypto.randomUUID();
  let summary = '';
  switch (action.type) {
    case 'question/add': {
      if (!text(action.text)) throw new Error('Enter a question.');
      if (lifecycle.questions.some(item => item.id === id)) throw new Error('This question already exists.');
      lifecycle = {...lifecycle,questions:[...lifecycle.questions,{id,versionId,text:text(action.text),evidence:text(action.evidence),assigneeId:personFor(thread,action.assigneeId),status:'open',at}]};
      summary = 'Question assigned'; break;
    }
    case 'question/answer': {
      const question = requireItem(lifecycle.questions,action.id);
      if (question.assigneeId !== action.actorId || !text(action.answer)) throw new Error('The assigned person must provide an answer.');
      lifecycle = {...lifecycle,questions:lifecycle.questions.map(item => item.id === action.id ? {...item,status:'answered',answer:text(action.answer),answeredAt:at} : item)};
      summary = 'Question answered'; break;
    }
    case 'question/reassign':
      requireItem(lifecycle.questions,action.id);
      lifecycle = {...lifecycle,questions:lifecycle.questions.map(item => item.id === action.id ? {...item,assigneeId:personFor(thread,action.assigneeId)} : item)};
      summary = 'Question reassigned'; break;
    case 'version/create': {
      const number = Math.max(...lifecycle.versions.map(item => item.number)) + 1;
      const next = {...version(number,text(action.description,'Revised version'),'preparing'),at,dependencies:inheritedDependencies(lifecycle)};
      lifecycle = {...lifecycle,currentVersionId:next.id,versions:[...lifecycle.versions,next],release:{...lifecycle.release,versionId:next.id,status:'awaiting-approval'}};
      summary = `${next.id} created`; break;
    }
    case 'review/record': {
      if (!thread.members?.some(member => member.id === action.actorId)) throw new Error('Choose a member of this thread.');
      if (!['approved','changes-requested'].includes(action.decision)) throw new Error('Choose a review decision.');
      lifecycle = {...lifecycle,reviews:[...lifecycle.reviews.filter(item => item.versionId !== versionId || item.actorId !== action.actorId),{id,versionId,actorId:action.actorId,decision:action.decision,comment:text(action.comment),at}]};
      summary = action.decision === 'approved' ? 'Version approved' : 'Changes requested'; break;
    }
    case 'review/remove':
      lifecycle = {...lifecycle,reviews:lifecycle.reviews.filter(item => item.versionId !== versionId || item.actorId !== action.actorId)};
      summary = 'Review withdrawn'; break;
    case 'preview/update': {
      if (!previewStates.includes(action.status)) throw new Error('Choose a valid preview state.');
      const previous = requireItem(lifecycle.versions,versionId);
      const checks = action.checks || previous.preview.checks;
      if (!Array.isArray(checks) || !checks.every(check => typeof check.id === 'string' && typeof check.label === 'string' && ['passed','failed','pending'].includes(check.status))) throw new Error('Invalid preview checks.');
      lifecycle = {...lifecycle,versions:lifecycle.versions.map(item => item.id === versionId ? {...item,preview:{...item.preview,status:action.status,checks:checks.map(check=>({...check}))}} : item)};
      summary = `Preview ${action.status}`; break;
    }
    case 'finding/add': {
      if (!text(action.title) || !['delivery','preview','release'].includes(action.stage)) throw new Error('Provide a finding and its stage.');
      if (lifecycle.findings.some(item => item.id === id)) throw new Error('This finding already exists.');
      const scope = action.scope === 'changed' ? 'changed' : 'agreed';
      lifecycle = {...lifecycle,findings:[...lifecycle.findings,{id,versionId,title:text(action.title),evidence:text(action.evidence),stage:action.stage,scope,status:'open',at}]};
      if (scope === 'changed') lifecycle = {...lifecycle,questions:[...lifecycle.questions,{id:`question-${id}`,versionId,text:`How should we address ${text(action.title)}?`,evidence:text(action.evidence),assigneeId:personFor(thread,action.assigneeId),status:'open',at}]};
      summary = 'Finding recorded'; break;
    }
    case 'finding/fix': {
      const finding = requireItem(lifecycle.findings, action.id);
      if (finding.scope !== 'agreed' || finding.status === 'resolved') throw new Error('This finding requires a scope decision before automatic remediation.');
      const number = Math.max(...lifecycle.versions.map(item => item.number)) + 1;
      const next = {...version(number, `Fix: ${finding.title}`, 'preparing'), at, findingId: finding.id, dependencies:inheritedDependencies(lifecycle), ...(finding.fixtureCase === 'calculator-decimal-fix' ? {fixtureCase:finding.fixtureCase} : {})};
      lifecycle = {...lifecycle,currentVersionId:next.id,versions:[...lifecycle.versions,next],findings:lifecycle.findings.map(item=>item.id === finding.id ? {...item,status:'fixing',remediationVersionId:next.id} : item),release:{...lifecycle.release,versionId:next.id,status:'awaiting-approval'}};
      summary = `${next.id} started to address ${finding.title}`; break;
    }
    case 'finding/resolve':
      requireItem(lifecycle.findings,action.id);
      if (!text(action.resolution)) throw new Error('Describe the resolution.');
      lifecycle = {...lifecycle,findings:lifecycle.findings.map(item => item.id === action.id ? {...item,status:'resolved',resolution:text(action.resolution),resolvedAt:at} : item)};
      summary = 'Finding resolved'; break;
    case 'release/policy':
      if (!policies.includes(action.policy)) throw new Error('Choose a release policy.');
      lifecycle = {...lifecycle,release:{...lifecycle.release,policy:action.policy}};
      summary = `Release policy changed to ${action.policy}`; break;
    case 'release/start':
      if (!eligible(lifecycle) || lifecycle.release.policy === 'hold' || !['ready','recovery-required'].includes(lifecycle.release.status)) throw new Error('Release requires current approvals, passing checks, and no hold.');
      lifecycle = {...lifecycle,release:{...lifecycle.release,status:'deploying',attempt:(lifecycle.release.attempt || 0) + 1}};
      summary = 'Release deployment started'; break;
    case 'release/deployed':
      if (lifecycle.release.status !== 'deploying') throw new Error('No deployment is in progress.');
      lifecycle = {...lifecycle,release:{...lifecycle.release,status:'verifying'}};
      summary = 'Deployment completed; smoke verification started'; break;
    case 'release/verify':
      if (lifecycle.release.status !== 'verifying' || typeof action.passed !== 'boolean') throw new Error('No release verification is in progress.');
      if (action.passed && !eligible(lifecycle)) throw new Error('Release verification requires current approvals and passing checks.');
      lifecycle = {...lifecycle,release:{...lifecycle.release,status:action.passed ? 'verified' : 'recovery-required',evidence:text(action.evidence),verifiedAt:action.passed ? at : null}};
      summary = action.passed ? 'Release verified' : 'Release smoke checks failed; recovery required'; break;
    default: throw new Error('Unknown lifecycle action.');
  }
  lifecycle = reconcile(lifecycle);
  return {...thread,lifecycle:{...lifecycle,events:[...lifecycle.events,{id:action.eventId || crypto.randomUUID(),type:action.type,versionId:action.type === 'version/create' ? lifecycle.currentVersionId : versionId,actorId:action.actorId,text:`${action.actorId ? `${memberName(thread.members, action.actorId)}: ` : ''}${summary} · ${action.type === 'version/create' || action.type === 'finding/fix' ? lifecycle.currentVersionId : versionId}`,comment:text(action.comment),at}]}};
}
export function validateLifecycle(lifecycle) {
  if (!lifecycle || !Array.isArray(lifecycle.versions) || lifecycle.versions.length === 0 || lifecycle.versions.length > 1000 || !Array.isArray(lifecycle.questions) || !Array.isArray(lifecycle.reviews) || !Array.isArray(lifecycle.findings) || !Array.isArray(lifecycle.events)) return false;
  const string = value => typeof value === 'string' && value.length <= 4000;
  const date = value => typeof value === 'string' && Number.isFinite(Date.parse(value));
  const ids = new Set(lifecycle.versions.map(item => item?.id));
  if (ids.size !== lifecycle.versions.length || !ids.has(lifecycle.currentVersionId)) return false;
  if (!lifecycle.versions.every(item => item && string(item.id) && item.id && string(item.description) && date(item.at) && Number.isInteger(item.number) && item.number > 0 && previewStates.includes(item.preview?.status) && Array.isArray(item.preview?.checks) && item.preview.checks.every(check => check && string(check.id) && string(check.label) && ['passed','failed','pending'].includes(check.status)))) return false;
  if (!lifecycle.versions.every(item => !item.dependencies || (Array.isArray(item.dependencies.questionIds) && Array.isArray(item.dependencies.findingIds) && item.dependencies.questionIds.every(id => lifecycle.questions.some(question=>question.id===id)) && item.dependencies.findingIds.every(id => lifecycle.findings.some(finding=>finding.id===id))))) return false;
  if (!policies.includes(lifecycle.release?.policy) || !releaseStates.includes(lifecycle.release?.status) || lifecycle.release?.versionId !== lifecycle.currentVersionId || !Array.isArray(lifecycle.release?.requiredReviewerIds) || !lifecycle.release.requiredReviewerIds.length || !lifecycle.release.requiredReviewerIds.every(string)) return false;
  if (![lifecycle.questions,lifecycle.reviews,lifecycle.findings,lifecycle.events].every(items => items.length <= 1000 && new Set(items.map(item=>item?.id)).size === items.length && items.every(item => item && string(item.id) && item.id && ids.has(item.versionId) && date(item.at)))) return false;
  return lifecycle.questions.every(item => string(item.text) && string(item.assigneeId) && ['open','answered'].includes(item.status) && (item.status !== 'answered' || string(item.answer))) && lifecycle.reviews.every(item => string(item.actorId) && ['approved','changes-requested'].includes(item.decision) && string(item.comment)) && lifecycle.findings.every(item => string(item.title) && ['delivery','preview','release'].includes(item.stage) && ['agreed','changed'].includes(item.scope) && ['open','fixing','resolved'].includes(item.status) && (!item.remediationVersionId || ids.has(item.remediationVersionId))) && lifecycle.events.every(item => string(item.type) && string(item.text));
}

// Local fixture receipts only; live service adapters must supply their own verified events.
export function advanceLocalLifecycle(thread) {
  if (thread.id !== 'DEMO-CALCULATOR') return thread;
  const lifecycle = lifecycleFor(thread);
  const versionId = lifecycle.currentVersionId;
  const current = lifecycle.versions.find(item => item.id === versionId);
  const attempt = lifecycle.release.attempt || 0;
  if (['preparing','updating'].includes(current.preview.status) && current.fixtureCase === 'calculator-decimal-fix') {
    let next = updateLifecycle(thread,{type:'preview/update',versionId,status:'ready',checks:[{id:'acceptance',label:'Acceptance checks',status:'passed',evidence:'Bundled Calculator decimal-fix scenario checks passed.'}],eventId:`local:${versionId}:preview-ready`});
    for (const finding of lifecycle.findings.filter(item => item.remediationVersionId === versionId && item.status === 'fixing')) next = updateLifecycle(next,{type:'finding/resolve',id:finding.id,versionId,resolution:`Bundled decimal-fix scenario verified in ${versionId}.`,eventId:`local:${versionId}:resolved:${finding.id}`});
    return next;
  }
  if (lifecycle.release.status === 'deploying') return updateLifecycle(thread,{type:'release/deployed',eventId:`local:${versionId}:attempt:${attempt}:deployed`,versionId});
  if (lifecycle.release.status === 'verifying') return updateLifecycle(thread,{type:'release/verify',passed:eligible(lifecycle),evidence:eligible(lifecycle) ? 'Calculator smoke checks passed: arithmetic, decimal display, keyboard input, and clear.' : 'Verification blocked by unresolved findings, questions, checks, or approvals.',eventId:`local:${versionId}:attempt:${attempt}:verified`,versionId});
  return thread;
}

export function calculatorLifecycleScenario(thread, scenario) {
  if (thread.id !== 'DEMO-CALCULATOR') throw new Error('Calculator scenarios require the Calculator thread.');
  if (scenario === 'preview-failure') {
    const lifecycle = lifecycleFor(thread);
    return {...thread,lifecycle:{...lifecycle,findings:[...lifecycle.findings,{id:'calculator-fixture-decimal',versionId:lifecycle.currentVersionId,title:'Decimal display regression',stage:'preview',scope:'agreed',status:'open',evidence:'Bundled scenario: 0.1 + 0.2 exposes a remainder.',fixtureCase:'calculator-decimal-fix',at:stamp}]}};
  }
  if (scenario === 'question') return updateLifecycle(thread,{type:'question/add',id:'calculator-layout-question',text:'Should keyboard shortcuts match the existing calculator?',assigneeId:thread.members?.find(member=>member.name === 'Sam')?.id,eventId:'scenario:question'});
  if (scenario === 'held') return updateLifecycle(thread,{type:'release/policy',policy:'hold',eventId:'scenario:held'});
  if (scenario === 'recovery') {
    const lifecycle = lifecycleFor(thread);
    return {...thread,lifecycle:{...lifecycle,release:{...lifecycle.release,status:'recovery-required',evidence:'Calculator fixture: deployed page failed its smoke check.'},events:[...lifecycle.events,{id:'scenario:recovery',type:'release/verify',versionId:lifecycle.currentVersionId,text:'Smoke verification failed; recovery required',at:stamp}]}};
  }
  throw new Error('Unknown Calculator scenario.');
}
