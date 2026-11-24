// What a thread follows, as the side panel shows it: grouped by kind (decisions, scopes, terms,
// lessons, then everything else), the most relevant first in each group, and one line that counts
// them while the group is closed. Pure: it presents the list Studio sends, which is the thread's own
// guidance (`acceptedKnowledge`, the records of `guidance`: a delivery's binding, or a selection
// seeded from the thread).

/** Group order and the words each group is counted with. */
const KINDS = [
  ['decision', 'Decisions', 'decision', 'decisions'],
  ['scope', 'Scopes', 'scope', 'scopes'],
  ['term', 'Terms', 'term', 'terms'],
  ['lesson', 'Lessons', 'lesson', 'lessons'],
  ['other', 'Other', 'document', 'documents'],
];
const FOLDERS = [['vocabulary/', 'term'], ['terms/', 'term'], ['notes/lessons/', 'lesson'], ['decisions/', 'decision'], ['scopes/', 'scope']];

/** A followed document's kind: its type, else the folder it lives in. */
export function followKind(record) {
  const type = String(record?.type ?? '').trim().toLowerCase();
  if (KINDS.some(([kind]) => kind === type)) return type;
  const path = String(record?.path ?? '');
  return FOLDERS.find(([prefix]) => path.startsWith(prefix))?.[1] ?? 'other';
}

const WORDS = /[a-z0-9]+/g;
const STOP = new Set(['a', 'an', 'and', 'the', 'of', 'to', 'in', 'on', 'for', 'with', 'is', 'are', 'it', 'its', 'by', 'or', 'at', 'as', 'be', 'from']);
const words = text => new Set((String(text ?? '').toLowerCase().match(WORDS) ?? []).filter(word => word.length > 2 && !STOP.has(word)));

/**
 * How relevant a followed document is to the thread: each area it applies to that the thread's own
 * documents apply to counts 10, each word its title shares with the thread's title counts 1.
 */
export function relevance(record, context) {
  const areas = new Set(context?.areas ?? []);
  const shared = (record?.appliesTo ?? []).filter(area => areas.has(area)).length;
  const title = words(context?.title);
  const overlap = [...words(record?.title)].filter(word => title.has(word)).length;
  return shared * 10 + overlap;
}

/** The groups, in kind order, each sorted most relevant first (ties keep their path order). */
export function followGroups(records, context) {
  const sorted = [...(records ?? [])].sort((a, b) => String(a.path).localeCompare(String(b.path)));
  return KINDS.map(([kind, label]) => {
    const items = sorted.filter(record => followKind(record) === kind)
      .map((record, index) => ({ record, index, score: relevance(record, context) }))
      .sort((a, b) => b.score - a.score || a.index - b.index)
      .map(item => item.record);
    return { kind, label, items };
  }).filter(group => group.items.length > 0);
}

/** "7 decisions and scopes", "1 term", "4 decisions, 2 scopes and 3 terms" → counted in one phrase. */
export function followSummary(records) {
  const groups = followGroups(records, null);
  const total = groups.reduce((sum, group) => sum + group.items.length, 0);
  if (!total) return '';
  const names = groups.map(group => {
    const [, , one, many] = KINDS.find(([kind]) => kind === group.kind);
    return group.items.length === 1 && groups.length === 1 ? one : many;
  });
  const list = names.length === 1 ? names[0] : `${names.slice(0, -1).join(', ')} and ${names.at(-1)}`;
  return `${total} ${list}`;
}

/** How many of a group show before Show all. */
export const FOLLOWS_SHOWN = 3;

/** The areas the thread's own documents apply to (`applies_to: [a, b]` in their front matter). */
export function threadAreas(contents) {
  return [...new Set((contents ?? []).flatMap(content => {
    const list = /applies_to:\s*\[([^\]]*)\]/.exec(String(content ?? ''))?.[1] ?? '';
    return list.split(',').map(area => area.trim().replace(/^['"]|['"]$/g, '')).filter(Boolean);
  }))];
}
