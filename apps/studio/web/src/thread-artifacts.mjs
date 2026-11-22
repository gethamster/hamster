// The thread page's one artifacts list and its "Who is involved" section, built from a thread's
// detail (`workspace/projection.rs::project_thread`). An artifact is anything the thread produced:
// knowledge, changes and delivery sandboxes. Today a thread has one environment, so the list shows
// at most one delivery sandbox; a list of a thread's sandboxes waits for its own record.
import { splitFrontmatter } from './markdown.mjs';
import { changeLabels } from './change-labels.mjs';
import { knowledgeHash } from './knowledge.mjs';
import { repositoryLabel } from './repository-label.mjs';
import { workSummaryText, workspaceLine } from './work-summary-text.mjs';
import { previewLine } from './preview-line.mjs';

/** A knowledge document's standing in the words the thread page shows. */
const STANDING_LABELS = {
  proposed: 'Proposed', accepted: 'Accepted', rejected: 'Rejected', superseded: 'Superseded',
  retired: 'Retired', reference: 'Reference',
};

/** The branch a sandbox's own change comes from: `threads/<threadId>`. */
const SANDBOX_BRANCH = /^threads\//;

/** A document's standing from its OKF frontmatter (`supabuild.status`), or `fallback` without one. */
function standingOf(content, fallback) {
  const status = splitFrontmatter(content).meta.find(([key]) => key === 'supabuild.status')?.[1];
  return status && STANDING_LABELS[status] ? status : fallback;
}

function titleOf(content, path) {
  const title = splitFrontmatter(content).meta.find(([key]) => key === 'title')?.[1];
  return title || String(path ?? '').split('/').pop() || 'Document';
}

/**
 * The knowledge the thread produced: its artifacts (opened in the thread's own document view, with
 * their reviews), then its knowledge proposals that no artifact already shows (opened on the
 * Knowledge page at the proposed revision). Each entry keeps its file's proposal, whose decision
 * the entry offers.
 */
function knowledge(thread) {
  const artifacts = thread.records?.artifacts ?? [];
  const proposals = thread.knowledgeProposals ?? [];
  const proposed = new Set(proposals.filter(proposal => proposal.current).map(proposal => proposal.fileId));
  const shown = new Set(artifacts.map(artifact => artifact.fileId).filter(Boolean));
  return [
    ...artifacts.map(artifact => {
      const standing = standingOf(artifact.content, proposed.has(artifact.fileId) ? 'proposed' : 'reference');
      return {
        kind: 'knowledge', key: `artifact:${artifact.id}`, title: artifact.title || titleOf(artifact.content, artifact.path),
        path: artifact.path ?? null, standing, label: STANDING_LABELS[standing], artifactId: artifact.id, href: null,
        proposal: (artifact.fileId && proposals.find(proposal => proposal.fileId === artifact.fileId)) || null,
      };
    }),
    ...proposals.filter(proposal => !shown.has(proposal.fileId)).map(proposal => {
      const standing = standingOf(proposal.file?.content, 'proposed');
      return {
        kind: 'knowledge', key: `proposal:${proposal.fileId}:${proposal.revision}`,
        title: titleOf(proposal.file?.content, proposal.file?.path), path: proposal.file?.path ?? null,
        standing, label: STANDING_LABELS[standing], artifactId: null,
        href: thread.projectId ? `#${knowledgeHash({ project: thread.projectId, doc: proposal.fileId, revision: proposal.revision })}` : null,
        proposal,
      };
    }),
  ];
}

/**
 * Where a change came from. A change raised from a person's branch names that branch
 * (`sourceBranch`, else a `branch` that is not the sandbox's own `threads/<threadId>`) and who
 * raised it (`raisedBy`, else who asked for its review). Without a branch name, as before
 * outside changes exist, every change comes from the delivery sandbox.
 */
export function changeOrigin(change) {
  const branch = [change.sourceBranch, change.branch].find(name => typeof name === 'string' && name && !SANDBOX_BRANCH.test(name));
  if (!branch) return { from: 'sandbox', branch: null, raisedBy: null, words: 'From the delivery sandbox' };
  const raisedBy = change.raisedBy || change.requestedBy || null;
  return {
    from: 'branch', branch, raisedBy,
    words: raisedBy ? `Raised by ${raisedBy} from ${branch}` : `Raised from ${branch}`,
  };
}

function changes(thread) {
  if (!thread.projectId) return [];
  return (thread.teamWork?.sourceChanges ?? []).map(change => {
    const origin = changeOrigin(change);
    return {
      kind: 'change', key: `change:${change.id}`, title: repositoryLabel(change.repository) || 'Change',
      state: change.state, label: changeLabels[change.state] ?? change.state, origin,
      href: `#releases?${new URLSearchParams({ project: thread.projectId, change: change.id })}`,
    };
  });
}

/**
 * The thread's delivery sandbox, when delegated work started one: its progress and, while the
 * viewer can open it, its live app preview. Work that never started has no sandbox.
 */
function sandboxes(thread) {
  const work = thread.teamWork;
  if (!work?.state && !work?.workspace) return [];
  const previews = (work.previews ?? []).map(preview => previewLine(thread.id, preview)).filter(Boolean);
  const open = previews.find(line => line.href) ?? null;
  return [{
    kind: 'sandbox', key: `sandbox:${work.workspace?.generation ?? work.recovery?.generation ?? 0}`,
    title: 'Delivery sandbox', progress: workSummaryText(work).headline || null, workspace: workspaceLine(work),
    href: open?.href ?? null, linkLabel: open ? 'Open preview' : null,
  }];
}

/** The thread's artifacts as one list: knowledge, changes, then delivery sandboxes, newest first. */
export function threadArtifacts(thread) {
  return [...knowledge(thread), ...changes(thread), ...sandboxes(thread)];
}

const ROLE_WORDS = { owner: 'Thread owner', reviewer: 'Release reviewer' };

/** The words for a member's role on the thread, as the People panel says them. */
export function roleWords(role) {
  return ROLE_WORDS[role] ?? 'Participant';
}

/**
 * Who is involved: the thread's members, then the local sessions working on it. A local session
 * (`localSessions`, from joining a thread) names its member, repository and branch; its line joins
 * that member's row, or stands as its own row for someone not listed. Without local sessions the
 * section lists the members alone.
 */
export function involvedPeople(thread) {
  const sessions = (Array.isArray(thread.localSessions) ? thread.localSessions : []).filter(session => session && typeof session === 'object');
  const sessionWords = session => {
    const where = [session.repository && repositoryLabel(session.repository), session.branch].filter(Boolean).join(' ');
    return where ? `Working from a local session on ${where}` : 'Working from a local session';
  };
  const members = (thread.members ?? []).map(member => {
    const own = sessions.filter(session => session.memberId === member.id).map(sessionWords);
    return { id: member.id, name: member.name, detail: [roleWords(member.role), ...own].join(' · ') };
  });
  const listed = new Set((thread.members ?? []).map(member => member.id));
  const others = sessions.filter(session => !listed.has(session.memberId)).map((session, index) => ({
    id: `session:${session.memberId ?? index}:${session.branch ?? ''}`, name: session.name || 'A teammate', detail: sessionWords(session),
  }));
  return [...members, ...others];
}
