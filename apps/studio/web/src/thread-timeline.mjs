// The thread page's timeline: what happened around the thread, as lines placed among its
// messages by time. Built only from the thread's detail (`workspace/projection.rs`), its
// conversation (`thread_conversation.rs`) and its work status (`team_work.rs` `status_with`);
// nothing here asks for more. A line without a time it can be placed at is left out, except an
// open question, which waits at the end. Teammate messages that name the thread are people's
// words, so they show as message bubbles (`exchangeMessages`), not as lines.
import { timelineIndex } from './timeline-placement.mjs';
import { repositoryLabel } from './repository-label.mjs';
import { changeTitle, changeOrigin } from './change-title.mjs';
import { memberName } from './member-name.mjs';
import { startImageLine } from './start-image.mjs';
import { displayTitle } from './display-title.mjs';
import { splitFrontmatter } from './markdown.mjs';
import { knowledgeHash } from './knowledge.mjs';
import { kindLabel, kindWithArticle, knowledgeKind } from './knowledge-kind.mjs';

const valid = at => typeof at === 'string' && Number.isFinite(Date.parse(at));
const changeHref = (projectId, id) => projectId ? `#releases?${new URLSearchParams({ project: projectId, change: id })}` : null;

/** Text compared as a reader would: case, spacing and a closing full stop do not count. */
const plain = text => String(text ?? '').trim().replace(/\s+/g, ' ').replace(/[.。]$/, '').toLowerCase();

/**
 * The line Chief posts as the member when it opens a thread (`delegate-thread:<op>`), when it
 * is the thread's first message: `restatesTitle` when it says no more than the thread's title.
 * Null when the thread opened with a message a person wrote.
 */
export function openingMessage(thread) {
  const first = thread?.messages?.[0];
  if (!first || !String(first.operationId ?? '').startsWith('delegate-thread:')) return null;
  return { id: first.id, text: first.text, restatesTitle: plain(first.text) === plain(thread.title) };
}

/**
 * The messages the timeline shows: without Chief's opening line when it restates the title, or
 * when the start line below already carries what it says.
 */
export function shownMessages(thread, messages) {
  const opening = openingMessage(thread);
  if (!opening || (!opening.restatesTitle && !startsFromChief(thread))) return messages;
  return messages.filter(message => message.id !== opening.id);
}

const startsFromChief = thread => Boolean(thread?.origin && valid(thread.origin.at));

/** The conversation with Chief that opened the thread, with Chief's opening line when it says more than the title. */
function origin(thread) {
  const start = thread.origin;
  if (!startsFromChief(thread)) return [];
  const by = start.by ? `${start.by}'s conversation with Chief` : 'a conversation with Chief';
  const opening = openingMessage(thread);
  return [{
    key: 'origin', kind: 'origin', at: start.at, text: `Started from ${by}`, conversationId: start.conversationId ?? null,
    opening: opening && !opening.restatesTitle ? opening.text : null,
  }];
}

/** Each local session that joined the thread. */
function sessions(thread) {
  return (Array.isArray(thread.localSessions) ? thread.localSessions : []).filter(session => session && valid(session.at)).map(session => {
    const where = [session.repository && repositoryLabel(session.repository), session.branch].filter(Boolean).join(' ');
    return {
      key: `session:${session.memberId ?? ''}:${session.branch ?? ''}`, kind: 'person', at: session.at,
      text: `${session.name || 'A teammate'} joined from a local session${where ? ` on ${where}` : ''}`,
    };
  });
}

/** Each delivery sandbox start, with the image it started from. */
function starts(work) {
  return (work?.startImages ?? []).filter(start => start && valid(start.at)).map(start => ({
    key: `start:${start.sandboxId ?? start.at}`, kind: 'sandbox', at: start.at, text: 'Delivery sandbox started',
    detail: startImageLine(start), title: start.image,
  }));
}

/** The delivery sandbox's last reported pause; earlier pauses are not recorded. */
function pause(work) {
  const workspace = work?.workspace;
  if (work?.state === 'stopped' || workspace?.phase !== 'suspended' || !valid(workspace.observedAt)) return [];
  return [{ key: `pause:${workspace.generation ?? 0}`, kind: 'sandbox', at: workspace.observedAt, text: 'Delivery sandbox paused', detail: 'Private draft saved' }];
}

/** Each result a delivery reported, with its title, its own words and the checks it cites. */
function results(work) {
  return (work?.results ?? []).filter(result => result && valid(result.at)).map(result => {
    const delivered = result.delivered ?? null;
    const checks = (result.validationRuns ?? [])
      .filter(run => Array.isArray(run.command) && run.command[0] !== 'system')
      .map(run => ({ command: run.command.join(' '), passed: run.exitCode === 0 }));
    return {
      key: `result:${result.fileId ?? result.at}`, kind: 'result', at: result.at,
      text: delivered?.title ? `Delivery finished: ${delivered.title}` : 'Delivery finished',
      details: delivered?.details ?? null, checks,
      repositories: (delivered?.repositories ?? []).map(repository => ({ ...repository, commit: String(repository.commit ?? '').slice(0, 7) })),
    };
  });
}

/** A stop or failure ends the work at its last update. */
function ending(work) {
  if (!valid(work?.updatedAt) || !['stopped', 'failed'].includes(work?.state)) return [];
  return [{ key: `end:${work.state}`, kind: 'sandbox', at: work.updatedAt, text: work.state === 'stopped' ? 'Delivery stopped' : 'Delivery failed' }];
}

/** Each change's moves: raised, then merged, rejected or held. */
function changes(thread) {
  const work = thread.teamWork;
  return (work?.sourceChanges ?? []).flatMap(change => {
    const title = changeTitle(change, work, thread.title);
    const href = changeHref(thread.projectId, change.id);
    const from = changeOrigin(change);
    const line = (suffix, at, text) => valid(at) ? [{ key: `change:${change.id}:${suffix}`, kind: 'change', at, text, change: title, href }] : [];
    const raisedBy = from.raisedBy ?? change.requestedBy;
    return [
      ...line('raised', change.raisedAt, `${raisedBy ? `${raisedBy} raised` : 'Raised'} a change`),
      ...(change.state === 'merged' ? line('merged', change.approvedAt ?? change.updatedAt, `${change.approvedBy ? `${change.approvedBy} merged` : 'Merged'} a change`) : []),
      ...(change.state === 'rejected' ? line('rejected', change.rejectedAt ?? change.updatedAt, `${change.rejectedBy ? `${change.rejectedBy} rejected` : 'Rejected'} a change`) : []),
      ...(change.state === 'held' ? line('held', change.updatedAt, 'Change held: it conflicts with its base branch') : []),
    ];
  });
}

/**
 * Each knowledge document on the thread, as who put it there said it ("Max published a lesson",
 * "Max proposed a decision"), and its acceptance; then each proposal brought to the thread that no
 * document on it already shows. A document and its own proposal read as one story.
 */
function knowledge(thread) {
  const proposals = thread.knowledgeProposals ?? [];
  const artifacts = thread.records?.artifacts ?? [];
  const shown = new Set(artifacts.map(artifact => artifact.fileId).filter(Boolean));
  const documents = artifacts.flatMap(artifact => {
    const proposal = (artifact.fileId && proposals.find(item => item.fileId === artifact.fileId)) || null;
    const type = knowledgeKind(artifact.content, artifact.path);
    const title = displayTitle({ title: artifact.title, path: artifact.path }, 'Document');
    const line = (suffix, at, text) => valid(at) ? [{ key: `knowledge:${artifact.id}:${suffix}`, kind: 'knowledge', at, text, change: title, artifactId: artifact.id, href: null }] : [];
    const verb = type === 'decision' || proposal ? 'proposed' : 'published';
    const waiting = verb === 'proposed' && !artifact.acceptedAt && !proposal?.acceptedAt ? waitingOn(proposalEntry(thread, artifact.fileId)) : null;
    return [
      // Dated by the document's own first publication; a document put on the thread later also
      // says so, quietly, at that time.
      ...line('on', artifact.publishedAt ?? artifact.at, said(artifact.publishedAt ? artifact.publishedBy : artifact.attachedBy, verb, kindWithArticle(type))).map(event => ({ ...event, detail: waiting })),
      ...line('accepted', artifact.acceptedAt ?? proposal?.acceptedAt, accepted(artifact.acceptedBy ?? proposal?.acceptedBy, type)),
      ...(addedLater(artifact) ? line('added', artifact.attachedAt, said(artifact.attachedBy, 'added', `the ${type} to this thread`)).map(event => ({ ...event, quiet: true })) : []),
    ];
  });
  const brought = proposals.filter(proposal => !shown.has(proposal.fileId)).flatMap(proposal => {
    const title = proposalTitle(proposal);
    const type = knowledgeKind(proposal.file?.content, proposal.file?.path);
    const href = thread.projectId ? `#${knowledgeHash({ project: thread.projectId, doc: proposal.fileId, revision: proposal.revision })}` : null;
    // Who brought it, from its conversation entry; earlier proposals have none.
    const entry = proposalEntry(thread, proposal.fileId);
    const line = (suffix, at, text, detail = null) => valid(at) ? [{ key: `proposal:${proposal.fileId}:${proposal.revision}:${suffix}`, kind: 'knowledge', at, text, change: title, artifactId: null, href, detail }] : [];
    return [
      ...line('proposed', proposal.proposedAt, said(entry?.by?.name ?? null, 'proposed', kindWithArticle(type)), waitingOn(entry)),
      ...line('accepted', proposal.acceptedAt, accepted(proposal.acceptedBy, type)),
    ];
  });
  return [...documents, ...brought];
}

/** The conversation entry that brought a document to the thread as a proposal. */
function proposalEntry(thread, fileId) {
  return (thread.conversation ?? []).find(entry => entry?.kind === 'proposal' && entry.about?.id === fileId) ?? null;
}

/** "Waiting on Ana and Ben": the deciders a proposal names. Naming them routes it; any approver may decide. */
function waitingOn(entry) {
  const names = (entry?.to ?? []).map(member => member?.name).filter(Boolean);
  if (!names.length) return null;
  const list = names.length === 1 ? names[0] : `${names.slice(0, -1).join(', ')} and ${names.at(-1)}`;
  return `Waiting on ${list}`;
}

/**
 * What people did around the thread that no other line shows, attributed: someone added or
 * removed, a comment on a proposal or a change, a proposal's revision (v1 → v2, with what changed
 * and the exchange it answers), a review request, and a proposal rejected or retired. Joins,
 * changes, acceptances and outcomes have their own lines above; messages are bubbles.
 */
function conversation(thread) {
  return (thread.conversation ?? []).filter(entry => entry && valid(entry.at)).flatMap(entry => {
    const base = { key: `entry:${entry.entryId}`, kind: 'conversation', at: entry.at, text: entry.summary, entry: entry.kind, quote: null, detail: null };
    switch (entry.kind) {
      case 'participant_added':
      case 'participant_removed':
        return [{ ...base, kind: 'person' }];
      // A comment on the thread itself is a person's words: a bubble (`exchangeMessages`).
      case 'comment':
        return entry.about ? [{ ...base, quote: entry.body ?? null }] : [];
      case 'review_requested':
        return [{ ...base, quote: entry.body ?? null }];
      case 'revision': {
        const answered = entry.data?.respondsTo?.by ? `In answer to ${entry.data.respondsTo.by}` : null;
        return [{ ...base, detail: [entry.data?.changed, answered].filter(Boolean).join(' · ') || null }];
      }
      case 'decision':
        return ['reject', 'retire'].includes(entry.data?.action) ? [{ ...base, quote: entry.body ?? null }] : [];
      default:
        return [];
    }
  });
}

const MEDIA_MARK = /\[media:([0-9a-f-]{36})\]/g;

/**
 * Teammate messages that name the thread, and comments on the thread itself, as the thread's bubbles show people's words:
 * the author, who it was for, and the words. `outgoing` is the viewer's own.
 */
export function exchangeMessages(thread) {
  const viewer = thread?.viewerId;
  const said = entry => (entry?.kind === 'message' && entry.body)
    || (entry?.kind === 'comment' && !entry.about && (entry.body || entry.data?.mediaIds?.length));
  return (thread?.conversation ?? []).filter(entry => said(entry) && valid(entry.at)).map(entry => {
    const to = (entry.to ?? []).map(member => member?.name).filter(Boolean);
    const verb = entry.data?.replyTo ? 'Reply to' : 'To';
    // Images are stored by id (`[media:<id>]`); the bubble shows them as the thread's media.
    const marked = [...String(entry.body ?? '').matchAll(MEDIA_MARK)].map(match => match[1]);
    const mediaIds = [...new Set([...(entry.data?.mediaIds ?? []), ...marked])];
    return {
      id: `entry:${entry.entryId}`, author: entry.by?.name ?? 'A teammate', authorId: entry.by?.memberId ?? undefined,
      text: String(entry.body ?? '').replace(MEDIA_MARK, '').replace(/[ \t]+\n/g, '\n').trim(), at: entry.at,
      metadata: entry.kind === 'message' && to.length ? `${verb} ${to.join(', ')}` : null, exchange: true, outgoing: Boolean(viewer && entry.by?.memberId === viewer),
      ...(mediaIds.length ? { mediaIds } : {}),
    };
  });
}

/** "Max published a lesson", or "Published a lesson" without a name. */
function said(by, verb, what) {
  return by ? `${by} ${verb} ${what}` : `${kindLabel(verb)} ${what}`;
}

/** Whether a document was put on the thread more than a minute after it was first published. */
function addedLater(artifact) {
  return valid(artifact.attachedAt) && valid(artifact.publishedAt)
    && Date.parse(artifact.attachedAt) - Date.parse(artifact.publishedAt) > 60_000;
}

/** "Max accepted the decision", or "Decision accepted" without a name. */
function accepted(by, type) {
  return by ? `${by} accepted the ${type}` : `${kindLabel(type)} accepted`;
}

/** A proposal's title from its frontmatter, else its file name. */
function proposalTitle(proposal) {
  const title = splitFrontmatter(proposal.file?.content ?? '').meta.find(([key]) => key === 'title')?.[1];
  return title || String(proposal.file?.path ?? '').split('/').pop() || 'Document';
}

/**
 * The delivery sandbox's questions: an answered one at its answer, with both; an open one at the
 * end, with who it waits for. The question's own time is not recorded.
 */
function questions(thread) {
  const work = thread.teamWork;
  return (work?.questions ?? []).flatMap(question => {
    if (question.answer != null) {
      return valid(question.answeredAt) ? [{
        key: `question:${question.id}`, kind: 'question', at: question.answeredAt, question: question.question,
        answer: question.answer, answeredBy: memberName(thread.members, question.answeredBy),
      }] : [];
    }
    const waiting = work?.state !== 'stopped' && work?.state !== 'failed';
    return [{
      key: `question:${question.id}`, kind: 'question', at: null, question: question.question, answer: null,
      questionId: waiting ? question.id : null, respondentId: question.respondentId,
      waitingFor: waiting ? memberName(thread.members, question.respondentId, 'an authorized teammate') : null,
    }];
  });
}

/** Every line, oldest first; an open question last. */
export function timelineEvents(thread) {
  if (!thread) return [];
  const work = thread.teamWork;
  const timed = [
    ...origin(thread), ...sessions(thread), ...starts(work), ...pause(work), ...results(work), ...ending(work),
    ...changes(thread), ...knowledge(thread), ...conversation(thread), ...questions(thread),
  ];
  return [
    ...timed.filter(event => event.at).sort((a, b) => Date.parse(a.at) - Date.parse(b.at)),
    ...timed.filter(event => !event.at),
  ];
}

/**
 * Where each line goes among `messages` (see `timelineIndex`): the thread's start always first,
 * since Chief opens the thread with its first message; an untimed line last.
 */
export function timelinePlacements(messages, events) {
  return events.map(event => ({
    event, index: event.kind === 'origin' ? 0 : event.at ? timelineIndex(messages, event.at) : messages.length,
  }));
}

/** A line's time as a reader scans it: the time today, else the day and time. */
export function eventTime(at, now = new Date()) {
  const date = new Date(at);
  if (Number.isNaN(date.getTime())) return '';
  const time = date.toLocaleTimeString('en-US', { hour: 'numeric', minute: '2-digit' });
  if (date.toDateString() === now.toDateString()) return time;
  const day = date.toLocaleDateString('en-US', { month: 'short', day: 'numeric', ...(date.getFullYear() === now.getFullYear() ? {} : { year: 'numeric' }) });
  return `${day}, ${time}`;
}
