import { markdownDocument } from './markdown.mjs';
import { displayTitle } from './display-title.mjs';

// The Knowledge snapshot and the last edit to this file can have different IDs.
export function decisionBody(project, pin, view) {
  const doc = view?.document;
  if (!project || !pin?.id || !pin.revision || view?.revision !== pin.revision || view.head !== pin.revision
    || (view.projectId != null && view.projectId !== project) || (doc?.projectId != null && doc.projectId !== project)
    || doc?.id !== pin.id || !doc.revision || doc.revision !== (pin.documentRevision ?? pin.revision)
    || doc.type?.toLowerCase() !== 'decision' || doc.standing !== 'accepted'
    || (doc.status != null && doc.status !== 'accepted') || displayTitle(doc) !== pin.title || doc.successor
    || typeof doc.content !== 'string') return null;
  // An accepted document can also have a pending edit. Only the accepted text belongs here.
  const {body,meta} = markdownDocument(doc.content, {omitTitle: pin.title});
  if (meta.some(([name,value]) => (name === 'supabuild.status' && value !== 'accepted')
    || (name === 'type' && value.toLowerCase() !== 'decision'))) return null;
  return body.trim() || null;
}

const methods = {
  require: {failure:'Fail if the required result is missing or different.', evidence:'Test a matching input.'},
  preserve: {failure:'Fail if the stated behavior changes.', evidence:'Run the same case on both revisions.'},
  invariant: {failure:'Fail on any counterexample.', evidence:'Check every state in a defined model.'},
};

function clauseKind(sentence) {
  if (/^(?:never|always|no\b.+\b(?:may|can|shall)|for (?:all|every|each)|(?:all|every)\b.+\b(?:must|shall))\b|\b(?:must|shall) (?:always|never)\b/i.test(sentence)) return 'invariant';
  if (/^(?:keep|retain|continue|preserve|maintain|do not change)\b|\b(?:unchanged|still|must remain|must continue)\b/i.test(sentence)) return 'preserve';
  return 'require';
}

// Only suggest a check when it shares a phrase. A passing status, a source link
// or the presence of a single check says nothing about what it tests.
function phrases(text) {
  const words = text.toLowerCase().match(/[\p{L}\p{N}]+/gu) ?? [];
  return new Set(words.flatMap((word, i) => i && word.length > 2 && words[i-1].length > 2
    && !/^(?:the|and|for|when|must|shall|not|with)$/.test(words[i-1])
    ? [words[i-1] + ' ' + word] : []));
}

function possibleCheck(claim, checks) {
  const terms = phrases(claim);
  let best = 0;
  let candidate;
  for (const check of checks) {
    if (!check.reportOnly || ['stale_contract','stale_head','no_contract'].includes(check.verdictStatus)) continue;
    const name = check.displayName || check.explanation || check.name;
    if (!name || name.length > 320) continue;
    const score = [...phrases(name)].filter(term => terms.has(term)).length;
    if (score > best) {
      best = score;
      candidate = {claim:name, requirementId:check.requirementId};
    }
  }
  return candidate;
}

// Keep the decision's words intact. Skip examples, commentary and long or
// incomplete clauses rather than abbreviating away a condition or exception.
function clauses(body) {
  const paragraphs = [];
  let fence = '';
  let skip = false;
  let partial = false;
  let start = true;
  for (const raw of body.split('\n')) {
    const line = raw.trim();
    const marker = /^(~{3,}|\x60{3,})/.exec(line)?.[1];
    if (marker && (!fence || marker.startsWith(fence))) fence = fence ? '' : marker;
    if (marker || fence || line.startsWith('>')) { start = true; partial = true; continue; }
    if (/^#+\s/.test(line)) {
      skip = /^#+\s+(?:background|context|rationale|examples?|alternatives?|history|motivation)\b/i.test(line);
      start = true;
      continue;
    }
    if (!line || skip) { start = true; continue; }
    const text = line.replace(/^(?:[-*+]|\d+[.)])\s+/, '');
    if (start || text !== line) paragraphs.push(text);
    else paragraphs[paragraphs.length-1] += ' ' + text;
    start = false;
  }
  const claims = new Set();
  const splitter = new Intl.Segmenter('en', {granularity:'sentence'});
  for (const paragraph of paragraphs) {
    for (const {segment} of splitter.segment(paragraph)) {
      const claim = segment.trim();
      if (claim.length > 320 || !/\p{L}/u.test(claim) || /[?:]$/.test(claim)
        || /^(?:for example|rationale|previously|background|alternatives?)\b/i.test(claim)) { partial = true; continue; }
      claims.add(claim);
    }
  }
  return {claims:[...claims],partial};
}

export function decisionReview(body, checks, row, from) {
  const {claims,partial} = clauses(body);
  // A long opening list of requirements should not hide a later invariant.
  const shown = new Set();
  for (const kind of Object.keys(methods)) {
    const first = claims.find(claim => clauseKind(claim) === kind);
    if (first) shown.add(first);
  }
  for (const claim of claims) {
    if (shown.size === 6) break;
    shown.add(claim);
  }
  const requirements = claims.filter(claim => shown.has(claim)).map(claim => {
    const kind = clauseKind(claim);
    const candidate = possibleCheck(claim, checks);
    return {kind,claim,...methods[kind],...(candidate ? {possibleCheck:candidate} : {})};
  });
  // A draft example comes solely from the reviewed observation. Empty objects
  // would turn a single case into an unconditional rule.
  const input = row.input;
  const chosen = from === 'before' || from === 'after' ? row[from] : null;
  const example = chosen && input && typeof input === 'object' && !Array.isArray(input) && Object.keys(input).length
    && Object.values(input).every(value => value === null || ['string','number','boolean'].includes(typeof value))
    ? {when:input, expect:chosen} : undefined;
  return {requirements, ...(example ? {example} : {}), partial:partial || claims.length > requirements.length || !requirements.length};
}
