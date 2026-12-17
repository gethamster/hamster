// The thread page's timeline: what happened around the thread, as lines placed among its
// messages by time. Built only from the thread's detail (`workspace/projection.rs`), its
// conversation (`thread_conversation.rs`) and its work status (`team_work.rs` `status_with`);
// nothing here asks for more. A line without a time it can be placed at is left out, except an
// open question, which waits at the end. Teammate messages that name the thread are people's
// words, so they show as message bubbles (`exchangeMessages`), not as lines.
import { timelineIndex } from './timeline-placement.mjs';
import { repositoryLabel } from './repository-label.mjs';
import { changeDescription, changeTitle, changeOrigin, subjectTitle } from './change-title.mjs';
import { memberName } from './member-name.mjs';
import { startImageLine } from './start-image.mjs';
import { recoveryTitle } from './recovery-notice.mjs';
import { displayTitle } from './display-title.mjs';
import { splitFrontmatter } from './markdown.mjs';
import { knowledgeHash, waitingOnNames } from './knowledge.mjs';
import { kindLabel, kindWithArticle, knowledgeKind } from './knowledge-kind.mjs';
import { revisionRuns } from './revision-runs.mjs';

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
      key: `session:${session.memberId ?? ''}:${session.branch ?? ''}`, kind: 'person', at: session.at, system: true, join: true,
      actor: session.name || null, text: `${session.name || 'A teammate'} joined from a local session${where ? ` on ${where}` : ''}`,
      joined: `Joined from a local session${where ? ` on ${where}` : ''}`,
    };
  });
}

/** Each delivery sandbox start, with the image it started from; the latest recovery's new sandbox says it replaced the lost one. */
function starts(work) {
  const recovery = work?.recovery;
  return (work?.startImages ?? []).filter(start => start && valid(start.at)).map(start => ({
    key: `start:${start.sandboxId ?? start.at}`, kind: 'sandbox', system: true, at: start.at,
    text: recovery && start.generation === recovery.generation ? recoveryTitle(recovery) : 'Delivery sandbox started',
    detail: startImageLine(start), title: start.image,
  }));
}

/**
 * The timeline's last line (`timelinePlacements`, in order) when it is a sandbox start with no message or line after
 * it: while the work moves, that line is still what the sandbox is doing. Anything newer takes over, so null.
 */
export function trailingSandboxStart(placements, messageCount) {
  const last = placements.at(-1);
  return last && last.index >= messageCount && last.event.key?.startsWith('start:') ? last.event.key : null;
}

/** The delivery sandbox's last reported pause; earlier pauses are not recorded. */
function pause(work) {
  const workspace = work?.workspace;
  if (work?.state === 'stopped' || workspace?.phase !== 'suspended' || !valid(workspace.observedAt)) return [];
  return [{ key: `pause:${workspace.generation ?? 0}`, kind: 'sandbox', system: true, at: workspace.observedAt, text: 'Delivery sandbox paused', detail: 'Private draft saved' }];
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

/**
 * A stop or failure ends the work at its last update. Its conversation entry, when recorded,
 * says who stopped it and why, or what failed.
 */
function ending(thread) {
  const work = thread.teamWork;
  if (!valid(work?.updatedAt) || !['stopped', 'failed'].includes(work?.state)) return [];
  const recorded = (thread.conversation ?? []).findLast(entry => entry?.kind === 'outcome' && entry.data?.state === work.state && valid(entry.at));
  return [{
    key: `end:${work.state}`, kind: 'sandbox', at: recorded?.at ?? work.updatedAt, actor: recorded?.by?.name ?? null,
    text: recorded?.summary ?? (work.state === 'stopped' ? 'Delivery stopped' : 'Delivery failed'),
  }];
}

/** Every conversation entry in order, flattening folded groups. */
function conversationEntries(thread) {
  return (thread?.conversation ?? []).flatMap(entry => entry?.kind === 'folded' ? entry.entries ?? [] : [entry]);
}

const RELEASE_ONLY_CHANGE_STATES = new Set(['published', 'deployed', 'checked']);
const RECORDED_CHANGE_STATES = new Set(['merged', 'rejected', 'closed', 'held', 'draft']);
const RAISED_ACTOR_STATES = new Set(['raised', 'pending', 'held', 'draft']);

/**
 * Latest standing state for each change recorded in `thread.conversation`, keyed by `about.id`.
 * Enriches timestamp-less `sourceChanges` (e.g. GitHub PRs) and synthesizes change lines when
 * `sourceChanges` omits them (e.g. viewers without GitHub OAuth read reach).
 */
function conversationChanges(entries) {
  const grouped = new Map();
  for (const entry of entries) {
    if (entry?.kind !== 'change' || typeof entry.about?.id !== 'string' || !entry.about.id) continue;
    const id = entry.about.id;
    let group = grouped.get(id);
    if (!group) {
      group = [];
      grouped.set(id, group);
    }
    group.push(entry);
  }
  const byId = new Map();
  for (const [id, group] of grouped) {
    const nonRelease = group.filter(entry => !RELEASE_ONLY_CHANGE_STATES.has(entry.data?.state));
    const standing = nonRelease.at(-1) ?? group.at(-1);
    const standingState = standing.data?.state;
    const raisedEntry = group.find(entry => entry.data?.state === 'raised') ?? null;
    const raisedAt = (valid(standing.data?.raisedAt) ? standing.data.raisedAt : null)
      ?? group.find(entry => valid(entry.data?.raisedAt))?.data.raisedAt
      ?? (raisedEntry && valid(raisedEntry.at) ? raisedEntry.at : null);
    const raisedBy = raisedEntry?.by?.name
      || (RAISED_ACTOR_STATES.has(standingState) ? standing.by?.name : null)
      || null;
    const state = RECORDED_CHANGE_STATES.has(standingState) ? standingState : 'pending';
    const title = standing.data?.title || standing.about?.title
      || group.findLast(entry => entry.data?.title)?.data.title
      || group.findLast(entry => entry.about?.title)?.about.title
      || null;
    const description = standing.data?.description
      ?? group.findLast(entry => entry.data?.description != null)?.data.description
      ?? null;
    const heads = [...new Set([
      standing.data?.headSha,
      standing.data?.mergeSha,
      ...group.flatMap(entry => [entry.data?.headSha, entry.data?.mergeSha]),
    ].filter(Boolean))];
    byId.set(id, {
      id,
      state,
      at: standing.at,
      actor: standing.by?.name ?? null,
      raisedAt,
      raisedBy,
      title,
      description,
      heads,
      repository: standing.data?.repository ?? null,
    });
  }
  return byId;
}

/**
 * Each change as one line that updates in place, at its latest event: "Max merged · <title> ·
 * 7:09 → 7:12 AM", "Max dropped · <title>" when rejected, "Max closed · <title>" when closed,
 * or "Max · <title> · Awaiting review" while it waits. Result notes about the change attach to it (`attachResults`).
 */
function changes(thread) {
  const work = thread.teamWork;
  const entries = conversationEntries(thread);
  const recordedById = conversationChanges(entries);
  const rendered = new Set();
  const shipped = id => released(thread, id, entries);

  const buildLine = ({ id, state, actor, verb, at, status, raisedAt, raisedBy, changeObj, heads }) => {
    if (!valid(at)) return null;
    const text = verb ? (actor ? `${actor} ${verb}` : kindLabel(verb)) : (actor ?? 'A change');
    // The item of the thread's remaining work the change was raised for rides beside its status.
    const item = raisedFor(thread, id, entries);
    const told = [status, item ? `For “${item}”` : null].filter(Boolean).join(' · ') || null;
    return {
      key: `change:${id}`, id, kind: 'change', system: true, actor: actor ?? null, state: state ?? null, at,
      since: valid(raisedAt) && raisedAt !== at ? raisedAt : null,
      text, status: told, change: changeTitle(changeObj, work, thread.title), description: changeDescription(changeObj),
      href: changeHref(thread.projectId, id), raisedBy: raisedBy ?? null, branch: changeObj.branch ?? null, heads, results: [],
    };
  };

  const stateDetails = (state, id, { approvedBy, approvedAt, rejectedBy, rejectedAt, closedBy, updatedAt, raisedAt, raisedBy, recorded }) => {
    const recordedActor = recorded?.state === state ? recorded.actor : null;
    if (state === 'merged') {
      return [approvedBy ?? recordedActor, 'merged', approvedAt ?? updatedAt ?? recorded?.at, shipped(id)];
    }
    if (state === 'rejected') {
      return [rejectedBy ?? recordedActor, 'dropped', rejectedAt ?? updatedAt ?? recorded?.at, null];
    }
    if (state === 'closed') {
      return [closedBy ?? rejectedBy ?? recordedActor, 'closed', rejectedAt ?? updatedAt ?? recorded?.at, null];
    }
    if (state === 'held') {
      return [raisedBy, null, updatedAt ?? raisedAt ?? recorded?.at, 'Awaiting review · conflicts with its base'];
    }
    if (state === 'draft') {
      return [raisedBy, null, updatedAt ?? raisedAt ?? recorded?.at, 'Draft'];
    }
    return [raisedBy, null, updatedAt ?? raisedAt ?? recorded?.at, 'Awaiting review'];
  };

  const lines = [];
  for (const change of work?.sourceChanges ?? []) {
    const recorded = recordedById.get(change.id) ?? null;
    const state = change.state === 'unavailable' && recorded ? recorded.state : change.state;
    const raisedBy = changeOrigin(change).raisedBy ?? change.requestedBy ?? recorded?.raisedBy ?? null;
    const raisedAt = change.raisedAt ?? recorded?.raisedAt ?? null;
    const changeObj = recorded ? {
      ...change,
      state,
      title: (change.state === 'unavailable' ? recorded.title : null) || change.title || recorded.title || undefined,
      description: change.description ?? recorded.description ?? undefined,
    } : change;
    const [actor, verb, at, status] = stateDetails(state, change.id, {
      approvedBy: change.approvedBy, approvedAt: change.approvedAt,
      rejectedBy: change.rejectedBy, rejectedAt: change.rejectedAt,
      closedBy: change.closedBy, updatedAt: change.updatedAt,
      raisedAt, raisedBy, recorded,
    });
    const heads = [...new Set([change.headSha, change.mergeSha, ...(recorded?.heads ?? [])].filter(Boolean))];
    const line = buildLine({ id: change.id, state, actor, verb, at, status, raisedAt, raisedBy, changeObj, heads });
    if (!line) continue;
    rendered.add(change.id);
    lines.push(line);
  }

  for (const [id, recorded] of recordedById) {
    if (rendered.has(id) || !valid(recorded.at)) continue;
    const changeObj = {
      id,
      provider: id.startsWith('github:') ? 'github' : undefined,
      title: recorded.title,
      description: recorded.description,
      repository: recorded.repository,
      branch: null,
    };
    const [actor, verb, at, status] = stateDetails(recorded.state, id, {
      raisedAt: recorded.raisedAt, raisedBy: recorded.raisedBy, recorded,
    });
    const line = buildLine({
      id, state: recorded.state, actor, verb, at, status,
      raisedAt: recorded.raisedAt, raisedBy: recorded.raisedBy, changeObj, heads: recorded.heads,
    });
    if (line) lines.push(line);
  }

  return lines;
}

/**
 * The item of the thread's remaining work a change was raised for (`remaining.rs`), from its
 * thread entries, one by one or folded into the change's line. Null for a change raised for none.
 */
function raisedFor(thread, id, entries = conversationEntries(thread)) {
  const named = entries.filter(entry => entry?.kind === 'change' && entry.about?.id === id && typeof entry.data?.item?.text === 'string' && entry.data.item.text);
  return named.length ? named[named.length - 1].data.item.text : null;
}

/**
 * Where Releases took a merged change, from its thread entries: "Live in production" once a
 * deploy build carries it, "Published" once a publish build does, else null. The entries come
 * one by one, or folded into the change's merged line as `data.release`.
 */
export function released(thread, id, entries = conversationEntries(thread)) {
  const stages = entries.filter(entry => entry?.kind === 'change' && entry.about?.id === id)
    .map(entry => entry.data?.release ?? (['published', 'deployed'].includes(entry.data?.state) ? { state: entry.data.state, environment: entry.data.environment } : null))
    .filter(Boolean);
  const stage = stages.find(s => s.state === 'deployed') ?? stages.find(s => s.state === 'published');
  const shipped = !stage ? null : stage.state === 'published' ? 'Published' : stage.environment ? `Live in ${stage.environment}` : 'Live';
  // A release check's result on a build that holds the change rides beside where it shipped.
  return [shipped, checked(entries, id)].filter(Boolean).join(' · ') || null;
}

/**
 * What release checks found on the builds that hold a merged change: "Checked: passed",
 * "Checked: failed at “<step>”" or "Checked: held at “<step>”", with ", rerun" when the check ran
 * again on that build, and the deployment target when more than one was checked. The newest
 * result per deployment target counts, so a rerun replaces the result it reran. The entries come
 * one by one (`data.state` checked), or folded into the change's line as `data.checks`. Null for a
 * change no check reported on.
 */
function checked(entries, id) {
  const latest = new Map();
  for (const entry of entries) {
    if (entry?.kind !== 'change' || entry.about?.id !== id) continue;
    const found = Array.isArray(entry.data?.checks) ? entry.data.checks : entry.data?.state === 'checked' ? [entry.data] : [];
    for (const check of found) {
      if (typeof check?.check !== 'string') continue;
      const target = check.deploymentTarget ?? '';
      latest.delete(target);
      latest.set(target, check);
    }
  }
  if (!latest.size) return null;
  const told = [...latest.values()].map(check => {
    const step = check.check !== 'passed' && check.step ? ` at “${check.step}”` : '';
    const target = latest.size > 1 && check.deploymentTarget ? ` on ${check.deploymentTarget}` : '';
    return `${check.check}${step}${target}${check.rerun ? ', rerun' : ''}`;
  });
  return `Checked: ${told.join('; ')}`;
}

const RESULT = /^results?$/i;

/** Whether a result note names the change: its id, branch, or the first seven or more characters of its head or merge commit. */
function names(note, change) {
  const text = `${note.title ?? ''}\n${note.content ?? ''}`;
  if ((change.branch && text.includes(change.branch)) || text.includes(change.id)) return true;
  return [...text.matchAll(/\b[0-9a-f]{7,40}\b/g)].some(([sha]) => change.heads.some(head => head.startsWith(sha)));
}

/** The change a result note is about: the one it names, else the latest its author raised before publishing it. */
function resultHome(note, lines) {
  const raised = line => Date.parse(line.since ?? line.at);
  return lines.find(line => names(note.result, line))
    ?? lines.filter(line => note.actor && line.raisedBy === note.actor && raised(line) <= Date.parse(note.at))
      .sort((a, b) => raised(b) - raised(a))[0]
    ?? null;
}

/**
 * Result notes about a change ride on its line ("1 result") instead of their own; a note about
 * no change stays a line.
 */
function attachResults(events) {
  const lines = events.filter(event => event.kind === 'change');
  const home = new Map(events.filter(event => event.result).flatMap(note => {
    const line = resultHome(note, lines);
    return line ? [[note.key, line.key]] : [];
  }));
  return events.filter(event => !home.has(event.key)).map(event => event.kind !== 'change' ? event : {
    ...event,
    results: events.filter(note => home.get(note.key) === event.key)
      .map(note => ({ key: note.key, title: note.change, artifactId: note.artifactId, href: note.href, at: note.at })),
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
    const by = artifact.publishedAt ? artifact.publishedBy : artifact.attachedBy;
    const waiting = verb === 'proposed' && !artifact.acceptedAt && !proposal?.acceptedAt ? waitingOn(proposalEntry(thread, artifact.fileId), thread.viewerId) : null;
    return [
      // Dated by the document's own first publication; a document put on the thread later also
      // says so, quietly, at that time.
      // A published note is system activity; a proposal is a person's ask, shown full size. A
      // published result may ride on its change's line (`attachResults`).
      ...line('on', artifact.publishedAt ?? artifact.at, said(by, verb, kindWithArticle(type))).map(event => ({
        ...event, detail: waiting, system: verb === 'published', actor: by ?? null,
        ...(verb === 'published' && RESULT.test(type) ? { result: { title, content: artifact.content ?? '' } } : {}),
      })),
      ...line('accepted', artifact.acceptedAt ?? proposal?.acceptedAt, accepted(artifact.acceptedBy ?? proposal?.acceptedBy, type))
        .map(event => ({ ...event, actor: artifact.acceptedBy ?? proposal?.acceptedBy ?? null })),
      ...(addedLater(artifact) ? line('added', artifact.attachedAt, said(artifact.attachedBy, 'added', `the ${type} to this thread`))
        .map(event => ({ ...event, quiet: true, system: true, actor: artifact.attachedBy ?? null })) : []),
    ];
  });
  const brought = proposals.filter(proposal => !shown.has(proposal.fileId)).flatMap(proposal => {
    const title = proposalTitle(proposal);
    const type = knowledgeKind(proposal.file?.content, proposal.file?.path);
    const href = thread.projectId ? `#${knowledgeHash({ project: thread.projectId, doc: proposal.fileId })}` : null;
    // Who brought it, from its conversation entry; earlier proposals have none.
    const entry = proposalEntry(thread, proposal.fileId);
    const line = (suffix, at, text, detail = null) => valid(at) ? [{ key: `proposal:${proposal.fileId}:${proposal.revision}:${suffix}`, kind: 'knowledge', at, text, change: title, artifactId: null, href, detail }] : [];
    return [
      ...line('proposed', proposal.proposedAt, said(entry?.by?.name ?? null, 'proposed', kindWithArticle(type)), waitingOn(entry, thread.viewerId))
        .map(event => ({ ...event, actor: entry?.by?.name ?? null })),
      ...line('accepted', proposal.acceptedAt, accepted(proposal.acceptedBy, type)).map(event => ({ ...event, actor: proposal.acceptedBy ?? null })),
    ];
  });
  return [...documents, ...brought];
}

/** The conversation entry that brought a document to the thread as a proposal. */
function proposalEntry(thread, fileId) {
  return (thread.conversation ?? []).find(entry => entry?.kind === 'proposal' && entry.about?.id === fileId) ?? null;
}

/** "Waiting on you and Ben": the deciders a proposal names. Naming them routes it; any approver may decide. */
function waitingOn(entry, viewerId) {
  const list = waitingOnNames(entry?.to, viewerId);
  return list ? `Waiting on ${list}` : null;
}

const PRIMARY_OUTCOME_STATES = new Set(['closed', 'reopened', 'finished', 'more_coming', 'completed', 'failed', 'stopped']);

/**
 * Visibility tier of a conversation entry (`thread_conversation.rs`): 'primary', 'quiet', or
 * 'hidden'. Uses the server-classified `entry.visibility` when present and falls back to the
 * identical classification for older payloads or test fixtures.
 */
export function entryVisibility(entry) {
  if (entry?.visibility === 'primary' || entry?.visibility === 'quiet' || entry?.visibility === 'hidden') {
    return entry.visibility;
  }
  switch (entry?.kind) {
    case 'comment':
    case 'media':
    case 'change':
    case 'revision':
    case 'review_requested':
    case 'shared':
    case 'proposal':
    case 'decision':
    case 'overlap':
    case 'hold':
      return 'primary';
    case 'outcome':
      return PRIMARY_OUTCOME_STATES.has(entry.data?.state) ? 'primary' : 'hidden';
    case 'joined':
    case 'participant_added':
    case 'participant_removed':
    case 'nudge':
      return 'quiet';
    default:
      return 'hidden';
  }
}

const overlapHref = data => /^[0-9a-f-]{36}$/i.test(data?.threadId ?? '') ? `#thread=${data.threadId}` : null;
const singleOverlap = entry => entry?.kind === 'overlap' && !entry.overlaps;

/** Studio gets individual notices. The MCP card gets the same run already grouped by the server. */
function overlapLine(base, entries, index) {
  const entry = entries[index];
  let overlaps = entry.overlaps;
  let text = entry.summary;
  if (!overlaps) {
    if (singleOverlap(entries[index + 1])) return [];
    let start = index;
    while (singleOverlap(entries[start - 1])) start--;
    if (start === index) return [{ ...base, href: overlapHref(entry.data) }];
    overlaps = entries.slice(start, index + 1).map(item => item.data);
    const scope = overlaps.every(item => item?.matchedBy === 'scope');
    text = `Overlaps with ${overlaps.length} threads${scope ? ' in the same code' : ''}`;
  }
  return [{
    ...base, text,
    overlaps: overlaps.map(item => item?.private
      ? { title: 'Private thread', href: null }
      : { title: item?.title || 'Another thread', href: overlapHref(item) }),
  }];
}

/**
 * What people did around the thread that no other line shows, attributed. Joins, changes,
 * acceptances and outcomes have their own lines; messages and comments are bubbles; back-to-back
 * revisions are one line (`revisionRuns`). Visibility follows the server's classification.
 */
function conversation(thread) {
  return revisionRuns((thread.conversation ?? []).filter(entry => entry && valid(entry.at))).flatMap((entry, index, entries) => {
    const base = { key: `entry:${entry.entryId}`, kind: 'conversation', at: entry.at, text: entry.summary, entry: entry.kind, quote: null, detail: null, actor: entry.by?.name ?? null };
    const visibility = entryVisibility(entry);
    if (visibility === 'hidden') {
      // Backwards-compatible fallback for older server payloads that still send hidden visibility
      // on rejected/retired decisions.
      return entry.kind === 'decision' && ['reject', 'retire'].includes(entry.data?.action)
        ? [{ ...base, quote: entry.body ?? null }]
        : [];
    }
    if (visibility === 'quiet') {
      if (entry.kind === 'joined') return [];
      if (entry.kind === 'participant_added' || entry.kind === 'participant_removed') {
        return [{ ...base, kind: 'person', system: true }];
      }
      return [{ ...base, system: true }];
    }
    switch (entry.kind) {
      // Comments are bubbles (`exchangeMessages`); media, changes, proposals, and accepted
      // decisions have dedicated renderers.
      case 'comment':
      case 'media':
      case 'change':
      case 'proposal':
        return [];
      case 'decision':
        // Accepted decisions are rendered by `knowledge`; rejected and retired proposals render here.
        return ['reject', 'retire'].includes(entry.data?.action)
          ? [{ ...base, quote: entry.body ?? null }]
          : [];
      case 'revision': {
        const answered = entry.data?.respondsTo?.by ? `In answer to ${entry.data.respondsTo.by}` : null;
        // A line that carries its two versions opens on its changes in the side panel.
        const artifactId = thread.projectId && revisionVersions(entry) ? revisionRecordId(entry.entryId) : null;
        // Its change note, the writer's reason, is quoted under the line.
        return [{ ...base, artifactId, quote: entry.body ?? null, detail: [entry.data?.changed, answered].filter(Boolean).join(' · ') || null }];
      }
      // Close and Reopen (decision 3b0dca1d): "<name> closed the thread as finished: <note>".
      // Delivery endings and results are rendered by `ending` and `results`.
      case 'outcome':
        return ['closed', 'reopened'].includes(entry.data?.state) ? [base] : [];
      case 'overlap':
        return overlapLine(base, entries, index);
      // A hold placed, renewed, lifted or ended: its line already says who, what and why.
      case 'hold':
        return [base];
      default:
        return [{ ...base, quote: entry.body ?? null }];
    }
  });
}

const REVISION = 'revision:';

/** The side panel id that opens a revision line on its changes. */
export const revisionRecordId = entryId => `${REVISION}${entryId}`;

/** The revision line a side panel id names, or null. */
export const revisionEntryId = recordId => typeof recordId === 'string' && recordId.startsWith(REVISION) ? recordId.slice(REVISION.length) : null;

/**
 * The two versions a revision line compares (`revision_lines.rs`): the version it shows and the
 * one before it, each a document at a published revision. Null for a line without them.
 */
export function revisionVersions(entry) {
  const data = entry?.kind === 'revision' ? entry.data : null;
  const documentId = data?.documentId ?? entry?.about?.id;
  if (!data?.revision || !documentId || !('previousRevision' in data)) return null;
  return { documentId, revision: data.revision, previousDocumentId: data.previousDocumentId ?? null, previousRevision: data.previousRevision ?? null };
}

const MEDIA_MARK = /\[media:([0-9a-f-]{36})\]/g;

/** The first line of a message, as a pill shows what a reply answers. */
const firstLine = text => String(text ?? '').replace(MEDIA_MARK, '').trim().split('\n')[0].trim();

/**
 * What a person's message or comment is about, shown as a pill above its bubble that links to
 * it: the change or proposal a comment is on, or the message a reply answers. Null otherwise.
 */
function aboutOf(thread, entry) {
  const about = entry.about;
  if (entry.kind === 'comment' && about?.kind === 'change') {
    return { kind: 'change', text: subjectTitle(about.title) || 'A change', href: changeHref(thread?.projectId, about.id), targetId: null, artifactId: null };
  }
  if (entry.kind === 'comment' && about?.kind === 'document') {
    const href = thread?.projectId ? `#${knowledgeHash({ project: thread.projectId, doc: about.id })}` : null;
    // A document on this thread opens in its side panel (`artifactId`), else by its Knowledge link.
    const artifact = (thread?.records?.artifacts ?? []).find(record => [record.id, record.documentId, record.fileId].includes(about.id));
    return { kind: 'document', text: about.title || 'A proposal', href, targetId: null, artifactId: artifact?.id ?? null };
  }
  const replyTo = entry.data?.replyTo;
  if (entry.kind === 'message' && replyTo) {
    const answered = (thread?.conversation ?? []).find(other => other?.kind === 'message' && other.about?.id === replyTo);
    if (!answered) return null;
    const words = firstLine(answered.body);
    return { kind: 'message', text: `${answered.by?.name ?? 'A teammate'}${words ? `: ${words}` : ''}`, href: null, targetId: `entry:${answered.entryId}`, artifactId: null };
  }
  return null;
}

/**
 * Teammate messages that name the thread, and comments on the thread and on its changes and
 * proposals, as the thread's bubbles show people's words: the author, who it was for, what it is
 * about (`about`, a pill above the bubble), and the words. `outgoing` is the viewer's own.
 */
export function exchangeMessages(thread) {
  const viewer = thread?.viewerId;
  const said = entry => (entry?.kind === 'message' && entry.body)
    || (entry?.kind === 'comment' && (entry.body || entry.data?.mediaIds?.length));
  return (thread?.conversation ?? []).filter(entry => said(entry) && valid(entry.at)).map(entry => {
    const to = (entry.to ?? []).map(member => member?.name).filter(Boolean);
    const verb = entry.data?.replyTo ? 'Reply to' : 'To';
    // Images are stored by id (`[media:<id>]`); the bubble shows them as the thread's media.
    const marked = [...String(entry.body ?? '').matchAll(MEDIA_MARK)].map(match => match[1]);
    const mediaIds = [...new Set([...(entry.data?.mediaIds ?? []), ...marked])];
    const about = aboutOf(thread, entry);
    // A delivery sandbox writes as the member it works for: its bubble says whose sandbox it is,
    // and it is never the viewer's own words.
    const sandbox = entry.kind === 'comment' && entry.data?.agent === 'delivery-sandbox';
    const author = sandbox
      ? `Delivery sandbox · for ${entry.by?.name ?? 'a teammate'}`
      : entry.by?.name ?? 'A teammate';
    return {
      id: `entry:${entry.entryId}`, author, authorId: sandbox ? undefined : entry.by?.memberId ?? undefined,
      text: String(entry.body ?? '').replace(MEDIA_MARK, '').replace(/[ \t]+\n/g, '\n').trim(), at: entry.at,
      metadata: entry.kind === 'message' && to.length ? `${verb} ${to.join(', ')}` : null, exchange: true, outgoing: Boolean(!sandbox && viewer && entry.by?.memberId === viewer),
      ...(mediaIds.length ? { mediaIds } : {}), ...(about ? { about } : {}),
      // Which agents acted on it, under the bubble (`pickups.rs`).
      ...(entry.pickedUp?.length ? { pickedUp: entry.pickedUp.filter(pickup => pickup?.as && valid(pickup.at)) } : {}),
      // A help entry: waiting until the thread's owner answers it (`help.rs`). Plain comments have none.
      ...(entry.help?.state ? { help: entry.help } : {}),
      // A claim on an item of the thread's remaining work (`remaining.rs`): the item it names.
      ...(entry.kind === 'comment' && entry.data?.kind === 'claim' && entry.data?.item?.text ? { claim: String(entry.data.item.text) } : {}),
      // Explicit milestone tag on a comment (`proposed_ux`, `as_built_ux`, `review`, `decision`), when present.
      ...(entry.kind === 'comment' && typeof entry.data?.milestone === 'string' && entry.data.milestone ? { milestone: entry.data.milestone } : {}),
    };
  });
}

/**
 * The holds placed from this thread that are in force, as the thread read gives them
 * (`holds`, from `thread_holds.rs`). Empty on a thread that holds nothing.
 */
export function activeHolds(thread) {
  return (Array.isArray(thread?.holds) ? thread.holds : [])
    .filter(hold => hold?.hold_id && hold.state === 'in_force')
    .map(hold => ({ holdId: hold.hold_id, holds: hold.holds ?? 'a release', expiresAt: hold.expires_at, by: hold.holder?.name ?? null }));
}

/**
 * The thread's list of remaining work, as the thread read gives it (`moreComing`, from
 * `remaining.rs`): each item, who claimed it and the change raised for it. Empty on a thread
 * whose "more coming" line is not a list, or that has none.
 */
export function remainingWork(thread) {
  return (Array.isArray(thread?.moreComing?.items) ? thread.moreComing.items : [])
    .filter(item => Number.isInteger(item?.item) && typeof item.text === 'string' && item.text)
    .map(item => ({
      item: item.item, text: item.text, claimedBy: item.claimedBy ? (item.claimedBy.name || 'Someone') : null,
      change: item.change?.id ? { id: item.change.id, title: item.change.title ?? null, state: item.change.state ?? null } : null,
    }));
}

/** How many help entries on the thread wait for the owner's answer; 0 on a thread nobody helped. */
export function helpWaiting(thread) {
  return (thread?.conversation ?? []).filter(entry => entry?.kind === 'comment' && entry.help?.state === 'waiting').length;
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

/** Every line, oldest first; an open question last. Each change is one line, carrying its results. */
export function timelineEvents(thread) {
  if (!thread) return [];
  const work = thread.teamWork;
  const timed = attachResults([
    ...origin(thread), ...sessions(thread), ...starts(work), ...pause(work), ...results(work), ...ending(thread),
    ...changes(thread), ...knowledge(thread), ...conversation(thread), ...questions(thread),
  ]);
  return [
    ...timed.filter(event => event.at).sort((a, b) => Date.parse(a.at) - Date.parse(b.at)),
    ...timed.filter(event => !event.at),
  ];
}

/**
 * A person's local-session join is told at once, as its own line at the time they joined
 * (decision 144ffc24, rule 7): it no longer waits for their first action to carry it. Kept as
 * the timeline's one step between events and messages; returns both lists unchanged.
 */
export function mergeJoins(events, messages) {
  return { events, messages };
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

/** "Nov 23, 7:09 AM" as its day ("Nov 23", or "" today) and its time ("7:09 AM"). */
const dayAndTime = text => {
  const at = text.lastIndexOf(', ');
  return at === -1 ? ['', text] : [text.slice(0, at), text.slice(at + 2)];
};

/** From one time to another, saying a shared day and AM or PM once: "7:09 → 7:12 AM", "Nov 23, 9:43 PM → Nov 24, 12:05 AM". */
export function timeSpan(from, to, now = new Date()) {
  const [start, end] = [eventTime(from, now), eventTime(to, now)];
  if (!start || start === end) return end;
  const [[startDay, startTime], [endDay, endTime]] = [dayAndTime(start), dayAndTime(end)];
  if (startDay !== endDay) return `${start} → ${end}`;
  const half = /\s(AM|PM)$/;
  const shortStart = startTime.match(half)?.[1] === endTime.match(half)?.[1] ? startTime.replace(half, '') : startTime;
  return `${startDay ? `${startDay}, ` : ''}${shortStart} → ${endTime}`;
}
