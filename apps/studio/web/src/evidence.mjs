// Evidence on a change or a Releases build: which media target a change names, how its items
// are laid out (a before and an after with the same pair side by side), and when an item was
// taken at an older head than the change shows now.

/** The media target of a change review id, or null when that kind of change takes no evidence. */
export function changeTarget(id) {
  if (typeof id !== 'string') return null;
  if (/^submission:[0-9a-f-]{36}$/i.test(id)) return `change:${id}`;
  if (/^github:[1-9][0-9]*:[1-9][0-9]*$/.test(id)) return `change:${id}`;
  return null;
}

/** The media target of a Releases build id (64 hexadecimal characters), or null. */
export function buildTarget(id) {
  return typeof id === 'string' && /^[0-9a-f]{64}$/i.test(id) ? `release:${id.toLowerCase()}` : null;
}

/** The short commit an item was taken at, when that is not the change's current head. */
export function takenAt(attachment, headSha) {
  const taken = attachment?.headSha;
  if (!taken || !headSha || taken.toLowerCase() === headSha.toLowerCase()) return null;
  return taken.slice(0, 7);
}

/**
 * Rows to show, in attach order: a before and an after that share a pair key form one row
 * (before first, placed at the earlier of the two); every other item is a row of its own.
 * Each entry is `{ media, attachment }` as the server lists it.
 */
export function evidenceRows(shown) {
  const rows = [];
  const open = new Map();
  for (const entry of shown) {
    const { side, pair } = entry.attachment;
    const waiting = pair && side ? open.get(pair) : undefined;
    if (waiting && waiting.length === 1 && waiting[0].attachment.side !== side) {
      waiting.push(entry);
      waiting.sort((a, b) => (a.attachment.side === 'before' ? -1 : 0) - (b.attachment.side === 'before' ? -1 : 0));
      open.delete(pair);
      continue;
    }
    const row = [entry];
    rows.push(row);
    if (pair && side) open.set(pair, row);
  }
  return rows;
}

/** Session links to an item's file and still. A video's still is its poster's, and an HTML page's its picture's,
 * when it has one. */
export function mediaLinks(media) {
  const base = `/api/v1/media/${encodeURIComponent(media.id)}`;
  const still = media.kind === 'image' ? `${base}/preview` : (media.posterId ? `${base}/preview` : null);
  return { src: base, still };
}

/** A caption from a file name: its words without the extension, at most 200 characters. */
export function captionFromFile(name) {
  const words = String(name ?? '').replace(/\.[^.]+$/, '').replace(/[_-]+/g, ' ').replace(/\s+/g, ' ').trim();
  return words.slice(0, 200);
}

export const EVIDENCE_TYPES = ['image/png', 'image/jpeg', 'image/webp', 'image/gif', 'video/mp4', 'video/webm'];

/** Whether an evidence check has any attached evidence items to view. */
export function hasAttachedEvidence(check) {
  return (check?.attached ?? 0) > 0;
}

const SINGLE_REASON_LIMIT = 240;
const SINGLE_REASON_PREVIEW = 220;
const LOWER_ABBREVIATIONS = /\b(?:e\.g|i\.e|vs|etc|cf|al)\.$/i;
const TITLE_ABBREVIATIONS = /\b(?:No|Mr|Mrs|Ms|Dr|Prof|Jr|Sr|St|Fig|Ref)\.$/;
const DOTTED_INITIALISM = /(?:^|[^A-Za-z0-9])(?:[A-Z]\.){2,}$/;
const LIST_MARKER_END = /(?:^|(?:[:—–]|\s-)\s+)\d+\.$/;
const BULLET_PREFIX = /^[-*•–—]\s+/;
const LIST_ITEM_PREFIX = /^(?:[-*•–—]\s+|\d+[.)]\s+)/;

/** Split explicit newline-separated list items while keeping hard-wrapped prose together. */
function splitLineList(raw) {
  const lines = raw.split(/\r?\n/).map(line => line.trim()).filter(Boolean);
  if (lines.length < 2) return null;
  const allListPrefixed = lines.every(line => LIST_ITEM_PREFIX.test(line));
  const looksLikeItems = allListPrefixed || lines.every((line, index) => (
    index === 0
    || LIST_ITEM_PREFIX.test(line)
    || /[.!?;:]$/.test(lines[index - 1])
  ));
  if (!looksLikeItems) return null;
  const items = lines
    .map(line => line.replace(LIST_ITEM_PREFIX, '').replace(/;\s*$/, '').trim())
    .filter(Boolean);
  return items.length > 1 ? items : null;
}

/** Split an inline sequential numbered list (`1. first 2. second` or `1) first 2) second`). */
function splitNumberedList(text) {
  const startMatch = text.match(/^1([.)])\s+/);
  if (!startMatch) return null;
  const delim = startMatch[1] === '.' ? '\\.' : '\\)';
  const items = [];
  let cursor = startMatch[0].length;
  let next = 2;
  while (cursor < text.length) {
    const rest = text.slice(cursor);
    const match = rest.match(new RegExp(`\\s+${next}${delim}\\s+`));
    if (!match || match.index === undefined) break;
    const item = rest.slice(0, match.index).replace(/;\s*$/, '').trim();
    if (item) items.push(item);
    cursor += match.index + match[0].length;
    next += 1;
  }
  if (items.length === 0) return null;
  const tail = text.slice(cursor).replace(/;\s*$/, '').trim();
  if (tail) items.push(tail);
  return items.length > 1 ? items : null;
}

/** Split a semicolon-separated list (`No live stack; DB tests skipped; CLI tests flaky` or `- a; - b`). */
function splitSemicolonList(text, { bulletedOnly = false } = {}) {
  if (!text.includes(';')) return null;
  const hasBulletedTail = /;\s*[-*•–—]\s+/.test(text);
  if (bulletedOnly && !hasBulletedTail) return null;
  const parts = text.split(/;\s*/).map(part => part.trim()).filter(Boolean);
  if (parts.length < 2) return null;
  if (hasBulletedTail) {
    const cleaned = parts.map(part => part.replace(BULLET_PREFIX, '').trim()).filter(Boolean);
    return cleaned.length > 1 ? cleaned : null;
  }
  const allTailCapitalized = parts.slice(1).every(part => /^[A-Z0-9“"'(`]/.test(part));
  if (parts.length >= 3 || allTailCapitalized) return parts;
  return null;
}

/** Split a blocked-evidence reason into sentence items without breaking on file names, versions, ellipses, or abbreviations. */
function splitSentences(text) {
  const items = [];
  let start = 0;
  for (let i = 0; i < text.length; i++) {
    const ch = text[i];
    if (ch !== '.' && ch !== '!' && ch !== '?') continue;
    if (ch === '.' && (text[i - 1] === '.' || text[i + 1] === '.')) continue;
    const rest = text.slice(i + 1);
    const boundaryMatch = rest.match(/^["'”’)\]`]*(\s+)(?=[A-Z0-9“"'(`])/);
    if (!boundaryMatch) continue;
    const beforeClose = text.slice(start, i + 1).trim();
    if (ch === '.' && (
      LOWER_ABBREVIATIONS.test(beforeClose)
      || TITLE_ABBREVIATIONS.test(beforeClose)
      || DOTTED_INITIALISM.test(beforeClose)
      || LIST_MARKER_END.test(beforeClose)
    )) continue;
    const end = i + 1 + boundaryMatch[0].length - boundaryMatch[1].length;
    const candidate = text.slice(start, end).trim();
    if (candidate) items.push(candidate);
    start = i + 1 + boundaryMatch[0].length;
    i = start - 1;
  }
  const tail = text.slice(start).trim();
  if (tail) items.push(tail);
  return items;
}

/** Split a blocked-evidence reason into display items across lines, explicit lists, sentences, or semicolons. */
function splitReasonItems(raw, full) {
  const fromLines = splitLineList(raw);
  if (fromLines) return fromLines;
  const fromNumbers = splitNumberedList(full);
  if (fromNumbers) return fromNumbers;
  const fromBulletedSemicolons = splitSemicolonList(full, { bulletedOnly: true });
  if (fromBulletedSemicolons) return fromBulletedSemicolons;
  const sentences = splitSentences(full);
  if (sentences.length > 1) return sentences;
  const fromSemicolons = splitSemicolonList(full);
  if (fromSemicolons) return fromSemicolons;
  return sentences;
}

/** Trim `text` to at most `limit` characters on a word boundary when possible, appending an ellipsis. */
function trimAtWord(text, limit) {
  if (text.length <= limit) return text;
  const slice = text.slice(0, limit);
  const boundary = slice.search(/\s+\S*$/);
  const head = (boundary > 0 ? slice.slice(0, boundary) : slice).trimEnd();
  return `${head}…`;
}

/**
 * Prepare a blocked-evidence reason for inline summary vs. expandable detail display.
 * Short single-sentence reasons stay inline; multi-sentence or overly long reasons collapse
 * to the first sentence (or a word-boundary preview) with an expand label.
 */
export function summarizeBlockedReason(reason) {
  const raw = String(reason ?? '');
  const full = raw.replace(/\s+/g, ' ').trim();
  if (!full) {
    const fallback = 'the description says why.';
    return { collapsible: false, summary: fallback, full: fallback, items: [fallback], expandLabel: '' };
  }
  const items = splitReasonItems(raw, full);
  if (items.length > 1) {
    return {
      collapsible: true,
      summary: items[0].length > SINGLE_REASON_LIMIT ? trimAtWord(items[0], SINGLE_REASON_PREVIEW) : items[0],
      full,
      items,
      expandLabel: `Show all ${items.length} items`,
    };
  }
  if (full.length > SINGLE_REASON_LIMIT) {
    return {
      collapsible: true,
      summary: trimAtWord(full, SINGLE_REASON_PREVIEW),
      full,
      items: [full],
      expandLabel: 'Show details',
    };
  }
  return { collapsible: false, summary: full, full, items: [full], expandLabel: '' };
}
