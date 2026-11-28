// Back-to-back revisions of one document by one person, told as one line (decision "A thread tells
// back-to-back revisions of one document by one person as one line"), the same rule as the server's
// `thread_conversation/runs.rs`: same person, same document, same kind (published or pending),
// nothing else in the conversation between them, each within REVISION_GAP_MS of the one before,
// and only the first may answer an exchange. The grouped entry keeps its latest revision's id,
// compares the first revision's earlier version with the last one's version, and lists each
// revision (`revisions`) so the side panel can open one on its own.

/** The longest wait between two revisions of one run. */
export const REVISION_GAP_MS = 30 * 60 * 1000;

const time = entry => Date.parse(entry?.at ?? '');

/** Whether `next` continues the run that ends with `last`. */
function continues(last, next) {
  return next?.kind === 'revision' && last?.kind === 'revision'
    && Boolean(next.by?.memberId) && next.by.memberId === last.by?.memberId
    && Boolean(next.about?.id) && next.about.id === last.about?.id
    && (next.data?.pending === true) === (last.data?.pending === true)
    && !next.data?.respondsTo
    && time(next) - time(last) <= REVISION_GAP_MS;
}

/** One step of a run, as the side panel lists it. */
const step = entry => ({
  entryId: entry.entryId, at: entry.at, from: entry.data?.from ?? null, to: entry.data?.to ?? null, changed: entry.data?.changed ?? null,
  documentId: entry.data?.documentId ?? entry.about?.id ?? null, revision: entry.data?.revision ?? null,
  previousDocumentId: entry.data?.previousDocumentId ?? null, previousRevision: entry.data?.previousRevision ?? null,
  body: entry.body ?? null,
});

/** "3 lines added, 1 removed; changed: Payload", or "title changed" when only the title did, as the server says it. */
export function changedLine(added, removed, sections) {
  if (added + removed === 0 && sections.length === 1 && sections[0] === 'title') return 'title changed';
  return `${added} ${added === 1 ? 'line' : 'lines'} added, ${removed} removed${sections.length ? `; changed: ${sections.join(', ')}` : ''}`;
}

/** "Max revised the proposal “Plan” 3 times: v1 → v4", as the server says it (`summary`). */
function runSummary(entry, times) {
  const by = entry.by?.name ?? 'Someone';
  const title = entry.about?.title ? ` “${entry.about.title}”` : '';
  const asked = entry.data?.respondsTo?.by ? `, answering ${entry.data.respondsTo.by}` : '';
  if (entry.data?.pending === true) return `${by} proposed changes to${title} ${times} times${asked}`;
  if (entry.data?.amended === true) return `${by} fixed the wording of${title} ${times} times${asked}`;
  return `${by} revised the proposal${title} ${times} times: v${entry.data?.from ?? 1} → v${entry.data?.to ?? times + 1}${asked}`;
}

/** A run of two or more revisions as one entry: summed lines, the sections any step changed. */
function told(run) {
  const [first, last] = [run[0], run.at(-1)];
  const sum = key => run.reduce((total, entry) => total + (Number(entry.data?.[key]) || 0), 0);
  const sections = [...new Set(run.flatMap(entry => Array.isArray(entry.data?.sections) ? entry.data.sections : []))];
  const [added, removed] = [sum('linesAdded'), sum('linesRemoved')];
  const data = {
    ...last.data, from: first.data?.from, previousRevision: first.data?.previousRevision ?? null,
    previousDocumentId: first.data?.previousDocumentId ?? null, respondsTo: first.data?.respondsTo ?? null,
    linesAdded: added, linesRemoved: removed, sections,
    changed: changedLine(added, removed, sections),
  };
  const titleBefore = run.map(item => item.data?.titleBefore).find(value => typeof value === 'string');
  if (titleBefore !== undefined) data.titleBefore = titleBefore;
  // Every revision's change note stays on the line, oldest first, each once.
  const notes = [...new Set(run.map(item => item.body).filter(note => typeof note === 'string' && note.trim()))];
  const entry = { ...last, ...(notes.length ? { body: notes.join('\n\n') } : {}), data, since: first.at, entryIds: run.map(item => item.entryId), revisions: run.map(step) };
  return { ...entry, summary: runSummary(entry, run.length) };
}

/** The conversation, oldest first, with each run of two or more revisions as one entry. */
export function revisionRuns(conversation) {
  const runs = [];
  for (const entry of Array.isArray(conversation) ? conversation : []) {
    const open = runs.at(-1);
    if (open && continues(open.at(-1), entry)) open.push(entry);
    else runs.push([entry]);
  }
  return runs.map(run => run.length > 1 ? told(run) : run[0]);
}
