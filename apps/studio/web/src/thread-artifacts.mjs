// The thread page's one artifacts list and its "Who is involved" section, built from a thread's
// detail (`workspace/projection.rs::project_thread`). An artifact is anything the thread produced:
// knowledge, changes and delivery sandboxes. Today a thread has one environment, so the list shows
// at most one delivery sandbox; a list of a thread's sandboxes waits for its own record.
import { splitFrontmatter } from './markdown.mjs';
import { changeLabels } from './change-labels.mjs';
import { knowledgeHash } from './knowledge.mjs';
import { repositoryLabel } from './repository-label.mjs';
import { previewLine } from './preview-line.mjs';
import { changeDescription, changeMeta, changeOrigin, changeTitle } from './change-title.mjs';
import { sandboxStatus, sandboxSummary } from './sandbox-summary.mjs';
import { kindLabel, knowledgeKind } from './knowledge-kind.mjs';

export { changeOrigin };

/** A knowledge document's standing in the words the thread page shows. */
const STANDING_LABELS = {
  proposed: 'Proposed', accepted: 'Accepted', rejected: 'Rejected', superseded: 'Superseded',
  retired: 'Retired', reference: 'Reference',
};

/** The dot beside a standing: a proposal still waits for a decision, accepted guidance is settled. */
const STANDING_TONES = { proposed: 'waiting', accepted: 'done', rejected: 'ended', superseded: 'ended', retired: 'ended' };

/** The dot beside a change's state: open ones wait for a person, held ones need attention, merged ones landed. */
const CHANGE_TONES = {
  available: 'waiting', pending: 'waiting', approved: 'waiting', merging: 'waiting', draft: 'waiting',
  held: 'attention', merged: 'done', rejected: 'ended', closed: 'ended',
};

/** A document's standing from its OKF frontmatter (`supabuild.status`), or `fallback` without one. */
function standingOf(content, fallback) {
  const status = splitFrontmatter(content).meta.find(([key]) => key === 'supabuild.status')?.[1];
  return status && STANDING_LABELS[status] ? status : fallback;
}

/** A proposal's standing from its file: proposed when the file says so (or cannot be read), reference
 * when the file has no lifecycle status, as a lesson or a result has. */
function proposalStanding(proposal) {
  const content = proposal?.file?.content;
  return content ? standingOf(content, 'reference') : 'proposed';
}

/** What kind of knowledge it is, then where it lives: "Lesson · notes/lessons/x.md". */
function metaOf(type, path) {
  return [kindLabel(type), path].filter(Boolean).join(' · ');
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
      const proposal = (artifact.fileId && proposals.find(proposal => proposal.fileId === artifact.fileId)) || null;
      // A document's standing is its own: a lesson or result without a lifecycle status is reference, even
      // when an agent brought it to the thread as a proposal, so it offers no decision.
      const standing = proposal?.acceptedAt ? 'accepted'
        : standingOf(artifact.content, proposed.has(artifact.fileId) ? proposalStanding(proposal) : 'reference');
      const type = knowledgeKind(artifact.content, artifact.path);
      return {
        kind: 'knowledge', key: `artifact:${artifact.id}`, title: artifact.title || titleOf(artifact.content, artifact.path),
        path: artifact.path ?? null, type, meta: metaOf(type, artifact.path), standing, label: STANDING_LABELS[standing], tone: STANDING_TONES[standing] ?? null,
        // A decided proposal offers no decision; its standing says how it was decided.
        artifactId: artifact.id, href: null, proposal: standing === 'proposed' ? proposal : null,
      };
    }),
    ...proposals.filter(proposal => !shown.has(proposal.fileId)).map(proposal => {
      // A proposal accepted at its revision is accepted, though its file still says proposed.
      const standing = proposal.acceptedAt ? 'accepted' : proposalStanding(proposal);
      const type = knowledgeKind(proposal.file?.content, proposal.file?.path);
      return {
        kind: 'knowledge', key: `proposal:${proposal.fileId}:${proposal.revision}`,
        title: titleOf(proposal.file?.content, proposal.file?.path), path: proposal.file?.path ?? null,
        type, meta: metaOf(type, proposal.file?.path), standing, label: STANDING_LABELS[standing], tone: STANDING_TONES[standing] ?? null, artifactId: null,
        href: thread.projectId ? `#${knowledgeHash({ project: thread.projectId, doc: proposal.fileId })}` : null,
        proposal: standing === 'proposed' ? proposal : null,
      };
    }),
  ];
}

/** Who merged a merged change, when the change says so. */
function decidedBy(change) {
  return change.state === 'merged' && typeof change.approvedBy === 'string' && change.approvedBy ? `Merged by ${change.approvedBy}` : null;
}

function changes(thread) {
  if (!thread.projectId) return [];
  return (thread.teamWork?.sourceChanges ?? []).map(change => {
    const origin = changeOrigin(change);
    return {
      kind: 'change', key: `change:${change.id}`, title: changeTitle(change, thread.teamWork, thread.title), description: changeDescription(change),
      meta: [changeMeta(change), decidedBy(change)].filter(Boolean).join(' · '), state: change.state,
      label: changeLabels[change.state] ?? change.state, tone: CHANGE_TONES[change.state] ?? null, open: !SETTLED.has(change.state), origin,
      href: `#releases?${new URLSearchParams({ project: thread.projectId, change: change.id })}`,
    };
  });
}

/**
 * The thread's delivery sandbox, when delegated work started one: a short status, a plain
 * summary, the full report for its details and, while the viewer can open it, its live app
 * preview. Work that never started has no sandbox.
 */
function sandboxes(thread) {
  const work = thread.teamWork;
  if (!work?.state && !work?.workspace) return [];
  const previews = (work.previews ?? []).map(preview => previewLine(thread.id, preview)).filter(Boolean);
  const open = previews.find(line => line.href) ?? null;
  return [{
    kind: 'sandbox', key: `sandbox:${work.workspace?.generation ?? work.recovery?.generation ?? 0}`,
    title: 'Delivery sandbox', status: sandboxStatus(work), ...sandboxSummary(work),
    href: open?.href ?? null, linkLabel: open ? 'Open preview' : null,
  }];
}

/** What the thread produced: its knowledge, then its delivery sandboxes. Changes are listed apart (`threadChanges`). */
export function threadArtifacts(thread) {
  return [...knowledge(thread), ...sandboxes(thread)];
}

/** Changes still waiting for a person or a merge come first; merged, rejected and closed ones after. */
const SETTLED = new Set(['merged', 'rejected', 'closed']);

/**
 * The changes raised on the thread, as Releases → Changes lists them: open ones (waiting for
 * approval, held or available to submit) first, then those already merged or rejected, each
 * group in the order the thread reads them.
 */
export function threadChanges(thread) {
  const all = changes(thread);
  return [...all.filter(change => !SETTLED.has(change.state)), ...all.filter(change => SETTLED.has(change.state))];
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
