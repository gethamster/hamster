// What kind of knowledge a document is, in the words the thread page says it: a lesson, a result,
// a decision and so on. From its OKF `type`, then the folder the local-dev skill publishes it in
// (`notes/lessons/`, `notes/results/`, `notes/concerns/`). Display only.
import { splitFrontmatter } from './markdown.mjs';

const FOLDERS = [['notes/lessons/', 'lesson'], ['notes/results/', 'result'], ['notes/concerns/', 'concern']];
const TYPES = new Set(['lesson', 'result', 'decision', 'scope', 'method', 'term', 'feature', 'reference', 'note']);

/** The kind: 'lesson', 'result', 'concern', 'decision', 'scope', … or 'document'. */
export function knowledgeKind(content, path) {
  const type = String(splitFrontmatter(content ?? '').meta.find(([key]) => key === 'type')?.[1] ?? '').trim().toLowerCase();
  if (type === 'decision' || type === 'scope') return type;
  const folder = FOLDERS.find(([prefix]) => String(path ?? '').startsWith(prefix));
  if (folder) return folder[1];
  return TYPES.has(type) ? type : 'document';
}

/** The kind as a label: 'Lesson', 'Decision', … */
export function kindLabel(kind) {
  return kind.charAt(0).toUpperCase() + kind.slice(1);
}

/** The kind with its article, as a timeline line says it: 'a lesson', 'an …'. */
export function kindWithArticle(kind) {
  return /^[aeiou]/.test(kind) ? `an ${kind}` : `a ${kind}`;
}
