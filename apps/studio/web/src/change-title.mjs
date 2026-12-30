// What a thread's change is called. A change's own words come first: its subject (the first
// commit of the change, kept by Studio with its file counts), then the branch a person raised
// it from, then what the delivery said it delivered or the scope it implements. The repository
// and branch are secondary detail (`changeMeta`).
import { repositoryLabel } from './repository-label.mjs';
import { displayTitle } from './display-title.mjs';
import { EMPHASIS_MARKS, readOutsideCode } from './markdown.mjs';

/** The branch a sandbox's own change comes from: `threads/<threadId>`. */
const SANDBOX_BRANCH = /^threads\//;
/** A conventional commit's type and scope (`feat(studio): `), which a reader does not need. */
const COMMIT_TYPE = /^[a-z]+(\([^)]*\))?!?:\s+/i;

const sentence = text => {
  const trimmed = String(text ?? '').trim();
  return trimmed ? `${trimmed[0].toUpperCase()}${trimmed.slice(1)}` : '';
};

/** A commit subject as a title: without its conventional type, starting with a capital. */
export function subjectTitle(subject) {
  return sentence(String(subject ?? '').trim().replace(COMMIT_TYPE, ''));
}

/** A branch name as a title: its last part, words split on `-` and `_`. */
export function branchTitle(branch) {
  const last = String(branch ?? '').split('/').filter(Boolean).pop() ?? '';
  return sentence(last.replace(/[-_]+/g, ' ').replace(/\s+/g, ' '));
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

/**
 * The change's title: its subject, else the branch it was raised from, else (for the delivery
 * sandbox's own change) the newest delivered title, the bound scope's title or the thread's.
 */
export function changeTitle(change, work, threadTitle) {
  // Studio sends the change's own title as its subject, already read as a title.
  const subject = String(change?.subject ?? '').trim();
  if (subject) return subject;
  if (change?.provider === 'github' || String(change?.id ?? '').startsWith('github:')) {
    const title = String(change?.title ?? '').trim();
    if (title) return title;
  }
  const origin = changeOrigin(change ?? {});
  if (origin.branch) return branchTitle(origin.branch) || origin.branch;
  const delivered = [...(work?.results ?? [])].reverse().find(result => result?.delivered?.title)?.delivered.title;
  if (delivered) return delivered;
  if (work?.scopeBinding?.scope) return displayTitle(work.scopeBinding.scope, '');
  return threadTitle?.trim() || repositoryLabel(change?.repository) || 'Change';
}

/** The change's own short description, trimmed, or null when it has none. */
export function changeDescription(change) {
  const text = typeof change?.description === 'string' ? change.description.trim() : '';
  return text || null;
}

/**
 * How Releases names a change: its own title (as Studio keeps it, the title it was raised with or
 * its first own commit's subject) read as a title, and the thread it is on as context, unless the
 * change is only named by that thread.
 */
export function releaseTitle(change) {
  const title = String(change?.title ?? '').trim() || 'Change';
  const thread = String(change?.threadTitle ?? '').trim();
  return { title, thread: thread && thread !== String(change?.title ?? '').trim() ? thread : null };
}

/** Markdown read as one line of plain text, for a list row: no emphasis marks, code ticks or link targets; code reads as written. */
export function plainText(markdown) {
  return readOutsideCode(String(markdown ?? ''), prose => prose
    .replace(/!?\[([^\]]*)\]\([^)]*\)/g, '$1')
    .replace(EMPHASIS_MARKS, '')
    .replace(/^\s*(#+|[-+>]|\d+\.)\s+/gm, ''))
    .replace(/\s+/g, ' ')
    .trim();
}

/** Markdown as plain text that keeps its lines, for a quiet description under a row or a timeline line. */
export function plainLines(markdown) {
  return String(markdown ?? '').split('\n').map(plainText).filter(Boolean).join('\n');
}

/** The change's secondary line: its repository, then where it came from. */
export function changeMeta(change) {
  return [repositoryLabel(change.repository), changeOrigin(change).words].filter(Boolean).join(' · ');
}
