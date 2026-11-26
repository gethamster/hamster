// What a thread follows, ordered by kind (decisions, scopes, terms, lessons, then everything else)
// and relevance, and the few most relevant the side panel lists. Pure: it orders the thread's own
// guidance (`acceptedKnowledge`, the records of `guidance`: a delivery's binding, or a selection
// seeded from the thread).

/** Kind order and labels used when ordering followed documents. */
const KINDS = [
  ['decision', 'Decisions'],
  ['scope', 'Scopes'],
  ['term', 'Terms'],
  ['lesson', 'Lessons'],
  ['other', 'Other'],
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

/** How many followed documents the side panel lists at most. */
export const FOLLOWS_SHOWN = 3;

/**
 * The few followed documents most relevant to the thread, for its one list: only those that share an area with the
 * thread's own documents or words with its title, most relevant first, then in kind order (decisions first); at most
 * `limit`. Guidance that relates to nothing the thread did is left out.
 */
export function relevantFollows(records, context, limit = FOLLOWS_SHOWN) {
  return followGroups(records, context).flatMap((group, order) => group.items.map(record => ({ record, order, score: relevance(record, context) })))
    .filter(item => item.score > 0)
    .sort((a, b) => b.score - a.score || a.order - b.order)
    .slice(0, limit)
    .map(item => item.record);
}

/** The areas the thread's own documents apply to (`applies_to: [a, b]` in their front matter). */
export function threadAreas(contents) {
  return [...new Set((contents ?? []).flatMap(content => {
    const list = /applies_to:\s*\[([^\]]*)\]/.exec(String(content ?? ''))?.[1] ?? '';
    return list.split(',').map(area => area.trim().replace(/^['"]|['"]$/g, '')).filter(Boolean);
  }))];
}
