// Pure, deterministic derivation helpers for Thread Visual Overview v2.
// Zero side effects, zero backend/DB changes.
import {
  classifyCommentMilestone,
  classifyMediaMilestone,
  isExcludedVisualArtifact,
} from './thread-milestones.mjs';
import { exchangeMessages, shownMessages } from './thread-timeline.mjs';
import { GROUP_WINDOW_MS, mediaTile } from './media-card.mjs';

export { isExcludedVisualArtifact };

const MEDIA_MARK = /\[media:([0-9a-f-]{36})\]/g;
const CHANGE_MEDIA_WINDOW_BEFORE_MS = 2 * 60 * 1000;
const CHANGE_MEDIA_WINDOW_AFTER_MS = 10 * 60 * 1000;

const validTime = at => typeof at === 'string' && Number.isFinite(Date.parse(at));
const timeMs = at => Date.parse(at);
const mediaActorKey = item => item?.byId ?? item?.by ?? null;

/** Strip `[media:<uuid>]` markers and collapse surrounding whitespace. */
function stripMediaMarks(text) {
  return String(text ?? '')
    .replace(MEDIA_MARK, '')
    .replace(/\r\n/g, '\n')
    .replace(/[ \t]+\n/g, '\n')
    .replace(/\n{3,}/g, '\n\n')
    .trim();
}

/** Flatten folded conversation entries in chronological order. */
function flatConversation(thread) {
  return (Array.isArray(thread?.conversation) ? thread.conversation : [])
    .flatMap(entry => entry?.kind === 'folded' ? (entry.entries ?? []) : [entry])
    .filter(Boolean);
}

function entryMediaIds(entry) {
  const fromData = Array.isArray(entry?.data?.mediaIds) ? entry.data.mediaIds : [];
  const fromBody = [...String(entry?.body ?? '').matchAll(MEDIA_MARK)].map(match => match[1]);
  return [...new Set([...fromData, ...fromBody])];
}

/**
 * Derive inline context summary and metadata for the Overview header block.
 * Precedence for `summary`: `thread.executionBrief` -> first non-system human message
 * -> opening human comment in `conversation` (all stripped of `[media:<uuid>]`).
 * Returns `summary: null` when nothing distinct from `thread.title` exists so the
 * UI never repeats the H1 verbatim.
 */
export function deriveThreadContext(thread, projects = []) {
  if (!thread || typeof thread !== 'object') {
    return {
      summary: null,
      projectName: null,
      starter: null,
      originLabel: null,
      updatedAt: null,
    };
  }

  const briefText = stripMediaMarks(thread.executionBrief);
  const messages = Array.isArray(thread.messages) ? thread.messages : [];
  const firstHuman = messages.find(message => {
    if (!message || message.assistant || message.system) return false;
    if (isAutomatedAuthor(message.author)) return false;
    return stripMediaMarks(message.text).length > 0;
  });
  const firstHumanText = firstHuman ? stripMediaMarks(firstHuman.text) : '';

  const conversationEntries = flatConversation(thread);
  const firstHumanComment = conversationEntries.find(entry => {
    if (!entry || entry.kind !== 'comment') return false;
    if (entry.data?.agent || isAutomatedAuthor(entry.by?.name)) return false;
    return stripMediaMarks(entry.body).length > 0;
  });
  const firstHumanCommentText = firstHumanComment ? stripMediaMarks(firstHumanComment.body) : '';

  const rawSummary = briefText || firstHumanText || firstHumanCommentText || stripMediaMarks(thread.title);
  const normalizedTitle = normalizeForCompare(thread.title);
  const summary = rawSummary && (!normalizedTitle || normalizeForCompare(rawSummary) !== normalizedTitle)
    ? rawSummary
    : null;

  const projectList = Array.isArray(projects) ? projects : [];
  const matchedProject = thread.projectId
    ? projectList.find(project => project && project.id === thread.projectId)
    : null;
  const projectName = matchedProject?.name || (typeof thread.project === 'string' && thread.project.trim() ? thread.project.trim() : null);

  const members = Array.isArray(thread.members) ? thread.members : [];
  const owner = members.find(member => member?.role === 'owner');
  const starter = (typeof thread.origin?.by === 'string' && thread.origin.by.trim())
    || (typeof thread.creator === 'string' && thread.creator.trim())
    || (typeof owner?.name === 'string' && owner.name.trim())
    || (typeof firstHuman?.author === 'string' && firstHuman.author.trim())
    || (typeof firstHumanComment?.by?.name === 'string' && firstHumanComment.by.name.trim())
    || null;

  const originLabel = typeof thread.origin?.conversationId === 'string' && thread.origin.conversationId.trim()
    ? 'Originated in Chief'
    : null;

  const candidateTimes = [
    thread.updatedAt,
    thread.teamWork?.updatedAt,
    ...messages.map(message => message?.at),
    ...conversationEntries.map(entry => entry?.at),
    ...(Array.isArray(thread.media) ? thread.media.map(item => item?.at) : []),
  ].filter(validTime);

  const updatedAt = candidateTimes.length
    ? candidateTimes.reduce((latest, at) => (timeMs(at) > timeMs(latest) ? at : latest), candidateTimes[0])
    : null;

  return {
    summary,
    projectName,
    starter,
    originLabel,
    updatedAt,
  };
}

function plural(count, singular, pluralWord = `${singular}s`) {
  return `${count} ${count === 1 ? singular : pluralWord}`;
}

function joinList(parts) {
  if (parts.length === 0) return '';
  if (parts.length === 1) return parts[0];
  if (parts.length === 2) return `${parts[0]} and ${parts[1]}`;
  return `${parts.slice(0, -1).join(', ')} and ${parts.at(-1)}`;
}

function capitalize(text) {
  if (!text) return '';
  return text.charAt(0).toUpperCase() + text.slice(1);
}

/**
 * Synthesize a crisp 1-sentence plain-English current state from
 * `thread.teamWork.attention`, `milestones`, and `thread.teamWork.sourceChanges`.
 */
export function deriveWhereWereAt(thread, milestones = []) {
  const list = Array.isArray(milestones) ? milestones : [];
  const changes = Array.isArray(thread?.teamWork?.sourceChanges)
    ? thread.teamWork.sourceChanges.filter(Boolean)
    : [];
  const attention = thread?.teamWork?.attention ?? null;
  const activityKind = thread?.teamWork?.activity?.kind ?? null;
  const isWorking = attention?.state === 'Working' || activityKind === 'active';

  const doneMilestones = list.filter(item => item.status === 'done');
  const remainingMilestones = list.filter(item => item.status !== 'done');

  const mergedChanges = changes.filter(change => change.state === 'merged').length
    || doneMilestones.filter(item => item.kind === 'change').length;
  const pendingChanges = changes.filter(change => !['merged', 'rejected', 'closed'].includes(change.state)).length
    || remainingMilestones.filter(item => item.kind === 'change').length;
  const openQuestions = remainingMilestones.filter(item => item.kind === 'question').length;
  const pendingDecisions = remainingMilestones.filter(item => item.kind === 'decision').length;

  if (attention?.status?.closed) {
    const { reason } = attention.status.closed;
    const lead = `Thread ${reason || 'closed'}`;
    const settled = mergedChanges > 0
      ? `${plural(mergedChanges, 'change')} merged`
      : `${plural(doneMilestones.length, 'milestone')} settled`;
    return {
      tone: reason === 'finished' ? 'done' : 'ended',
      sentence: doneMilestones.length > 0 || mergedChanges > 0
        ? `${lead} — ${settled}.`
        : `${lead}.`,
    };
  }

  // The checks that stop a change, in the server's words, when nothing else on the thread waits.
  if (attention?.waitingFor?.kind === 'change_checks' && !openQuestions && !pendingDecisions) {
    return { tone: 'wait', sentence: attention.waitingFor.message };
  }

  const stoppedByChecks = changes.filter(change => change.checksWait).length;
  const awaitingReview = Math.max(0, pendingChanges - stoppedByChecks);
  const remainingParts = [];
  if (awaitingReview > 0) remainingParts.push(`${plural(awaitingReview, 'change')} awaiting review`);
  if (stoppedByChecks > 0) remainingParts.push(`${plural(stoppedByChecks, 'change')} waiting for checks to pass`);
  if (openQuestions > 0) remainingParts.push(`${plural(openQuestions, 'open question')}`);
  if (pendingDecisions > 0) remainingParts.push(`${plural(pendingDecisions, 'decision')} awaiting acceptance`);

  if (remainingParts.length > 0) {
    const lead = capitalize(joinList(remainingParts));
    const tail = mergedChanges > 0
      ? `; ${plural(mergedChanges, 'change')} merged and verified.`
      : doneMilestones.length > 0
        ? `; ${plural(doneMilestones.length, 'milestone')} settled.`
        : '.';
    const tone = isWorking
      ? 'working'
      : (pendingChanges > 0 || pendingDecisions > 0 || remainingMilestones.some(item => item.status === 'wait'))
        ? 'wait'
        : 'open';
    return {
      tone,
      sentence: isWorking ? `Work in progress — ${lead.charAt(0).toLowerCase()}${lead.slice(1)}${tail}` : `${lead}${tail}`,
    };
  }

  if (remainingMilestones.length > 0) {
    const lead = capitalize(`${plural(remainingMilestones.length, 'milestone')} remaining`);
    const tail = mergedChanges > 0
      ? `; ${plural(mergedChanges, 'change')} merged.`
      : doneMilestones.length > 0
        ? `; ${plural(doneMilestones.length, 'milestone')} settled.`
        : '.';
    return {
      tone: isWorking ? 'working' : (remainingMilestones.some(item => item.status === 'wait') ? 'wait' : 'open'),
      sentence: isWorking ? `Work in progress — ${lead.charAt(0).toLowerCase()}${lead.slice(1)}${tail}` : `${lead}${tail}`,
    };
  }

  if (isWorking) {
    const stage = typeof attention?.stage === 'string' && attention.stage.trim()
      ? attention.stage.trim()
      : 'Work in progress';
    return {
      tone: 'working',
      sentence: stage.endsWith('.') ? stage : `${stage}.`,
    };
  }

  if (doneMilestones.length > 0 || mergedChanges > 0) {
    const sentence = mergedChanges > 0
      ? `All ${plural(mergedChanges, 'change')} merged and verified — nothing remaining.`
      : `All ${plural(doneMilestones.length, 'milestone')} settled — nothing remaining.`;
    return { tone: 'done', sentence };
  }

  const fallback = attention?.waitingFor?.message || attention?.stage || 'Thread is open with no active blockers';
  return {
    tone: 'open',
    sentence: fallback.endsWith('.') ? fallback : `${fallback}.`,
  };
}

function compareByTime(a, b) {
  const ta = validTime(a?.at) ? timeMs(a.at) : -Infinity;
  const tb = validTime(b?.at) ? timeMs(b.at) : -Infinity;
  return ta - tb;
}

const DARK_THEME_RE = /(?:^|[^a-z0-9])dark(?:[^a-z0-9]|$)/i;
const LIGHT_THEME_RE = /(?:^|[^a-z0-9])light(?:[^a-z0-9]|$)/i;
const LANDSCAPE_TEXT_RE = /(?:^|[^a-z0-9])(desktop|wide|landscape|1440|1280|1920)(?:[^a-z0-9]|$)/i;
const PORTRAIT_TEXT_RE = /(?:^|[^a-z0-9])(mobile|phone|narrow|portrait|390|375|414)(?:[^a-z0-9]|$)/i;
const SPLIT_MAX_ASPECT_RATIO_DELTA = 1.25;
const WIDE_PAIR_BOTH_ASPECT_RATIO = 1.8;
const WIDE_PAIR_SINGLE_ASPECT_RATIO = 2.0;

function positiveDimensions(dims) {
  const width = Number(dims?.width ?? 0);
  const height = Number(dims?.height ?? 0);
  if (Number.isFinite(width) && Number.isFinite(height) && width > 0 && height > 0) {
    return { width, height, ratio: width / height };
  }
  return null;
}

/**
 * Whether a Before/After pair has matching enough aspect ratios for overlaid Split comparison.
 * Both images must have known positive dimensions within 1.25x aspect ratio of each other.
 */
export function canSplitBeforeAfterPair(beforeDims, afterDims) {
  const before = positiveDimensions(beforeDims);
  const after = positiveDimensions(afterDims);
  if (!before || !after) return false;
  return Math.max(before.ratio / after.ratio, after.ratio / before.ratio) <= SPLIT_MAX_ASPECT_RATIO_DELTA;
}

/**
 * Smart default comparison view mode for a Before/After pair.
 * Wide horizontal landscape pairs default to `stacked` so each strip stays full-width;
 * all other pairs default to `side-by-side`.
 */
export function defaultBeforeAfterMode(beforeDims, afterDims) {
  const before = positiveDimensions(beforeDims);
  const after = positiveDimensions(afterDims);
  if (!before || !after) return 'side-by-side';
  const bothLandscape = before.width > before.height && after.width > after.height;
  if (!bothLandscape) return 'side-by-side';
  if (
    (before.ratio >= WIDE_PAIR_BOTH_ASPECT_RATIO && after.ratio >= WIDE_PAIR_BOTH_ASPECT_RATIO)
    || before.ratio >= WIDE_PAIR_SINGLE_ASPECT_RATIO
    || after.ratio >= WIDE_PAIR_SINGLE_ASPECT_RATIO
  ) {
    return 'stacked';
  }
  return 'side-by-side';
}

/**
 * Resolve the effective Before/After view mode, falling back from `split` to the pair's
 * non-split default whenever the active pair is not split-compatible.
 */
export function resolveBeforeAfterMode(currentMode, beforeDims, afterDims) {
  if (currentMode === 'split' && !canSplitBeforeAfterPair(beforeDims, afterDims)) {
    return defaultBeforeAfterMode(beforeDims, afterDims);
  }
  if (currentMode === 'side-by-side' || currentMode === 'stacked' || currentMode === 'split') {
    return currentMode;
  }
  return defaultBeforeAfterMode(beforeDims, afterDims);
}

function inferPairOrientation(pair) {
  const afterW = Number(pair?.after?.width ?? 0);
  const afterH = Number(pair?.after?.height ?? 0);
  const beforeW = Number(pair?.before?.width ?? 0);
  const beforeH = Number(pair?.before?.height ?? 0);
  const width = afterW > 0 && afterH > 0 ? afterW : beforeW;
  const height = afterW > 0 && afterH > 0 ? afterH : beforeH;
  if (width > 0 && height > 0) {
    if (width > height) return 'landscape';
    if (height > width) return 'portrait';
    return 'unknown';
  }
  const text = [pair?.id, pair?.after?.caption, pair?.before?.caption, pair?.after?.filename, pair?.before?.filename]
    .filter(Boolean)
    .join(' ');
  const isLandscape = LANDSCAPE_TEXT_RE.test(text);
  const isPortrait = PORTRAIT_TEXT_RE.test(text);
  if (isLandscape && !isPortrait) return 'landscape';
  if (isPortrait && !isLandscape) return 'portrait';
  return 'unknown';
}

function inferPairTheme(pair) {
  const text = [pair?.id, pair?.after?.caption, pair?.before?.caption, pair?.after?.filename, pair?.before?.filename]
    .filter(Boolean)
    .join(' ');
  const hasDark = DARK_THEME_RE.test(text);
  const hasLight = LIGHT_THEME_RE.test(text);
  if (hasDark && !hasLight) return 'dark';
  if (hasLight && !hasDark) return 'light';
  return null;
}

function pairLatestTimeMs(pair) {
  const times = [pair?.before?.at, pair?.after?.at].filter(validTime).map(timeMs);
  return times.length ? Math.max(...times) : -Infinity;
}

function orientationRank(orientation) {
  if (orientation === 'landscape') return 0;
  if (orientation === 'portrait') return 2;
  return 1;
}

function themeRank(pairTheme, activeTheme) {
  const target = activeTheme === 'dark' || activeTheme === 'light' ? activeTheme : 'light';
  if (pairTheme === target) return 0;
  if (pairTheme === null) return 1;
  return 2;
}

const PASS_GAP_MS = 15 * 60 * 1000;
// A caption names its side as "Before: x" or, with a short note, "Before, live: x".
const CAPTION_BEFORE_PREFIX_RE = /^before(?:(?:,[^:]{1,40}(?=:))?\s*(?:[:—–-]|·)\s*|\s+)/i;
const CAPTION_AFTER_PREFIX_RE = /^after(?:(?:,[^:]{1,40}(?=:))?\s*(?:[:—–-]|·)\s*|\s+)/i;
const CAPTION_BEFORE_STRICT_RE = /^before(?:,[^:]{1,40}(?=:))?\s*(?:[:—–-]|·)\s*/i;
const CAPTION_AFTER_STRICT_RE = /^after(?:,[^:]{1,40}(?=:))?\s*(?:[:—–-]|·)\s*/i;
const THEME_STRIP_RE = /\b(?:light|dark)(?:\s+(?:mode|theme))?\b/gi;
const STOP_WORDS = new Set(['the', 'a', 'an', 'in', 'on', 'of', 'for', 'with', 'and', 'to', 'at', 'by', 'from', 'vs']);

function stripSidePrefix(text) {
  return String(text ?? '')
    .trim()
    .replace(CAPTION_BEFORE_STRICT_RE, '')
    .replace(CAPTION_AFTER_STRICT_RE, '')
    .trim();
}

function normalizeCaptionText(text) {
  return stripSidePrefix(text)
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, ' ')
    .trim();
}

function stemTokens(stem) {
  return new Set(
    String(stem ?? '')
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, ' ')
      .trim()
      .split(/\s+/)
      .filter(tok => tok.length >= 2 && !STOP_WORDS.has(tok)),
  );
}

function jaccardSimilarity(tokensA, tokensB) {
  if (tokensA.size === 0 || tokensB.size === 0) return 0;
  let intersection = 0;
  for (const tok of tokensA) {
    if (tokensB.has(tok)) intersection += 1;
  }
  const union = tokensA.size + tokensB.size - intersection;
  return union > 0 ? intersection / union : 0;
}

function inferItemOrientation(item) {
  const width = Number(item?.width ?? 0);
  const height = Number(item?.height ?? 0);
  if (width > 0 && height > 0) {
    if (width > height) return 'landscape';
    if (height > width) return 'portrait';
    return 'unknown';
  }
  const text = [item?.pair, item?.caption, item?.filename].filter(Boolean).join(' ');
  const isLandscape = LANDSCAPE_TEXT_RE.test(text);
  const isPortrait = PORTRAIT_TEXT_RE.test(text);
  if (isLandscape && !isPortrait) return 'landscape';
  if (isPortrait && !isLandscape) return 'portrait';
  return 'unknown';
}

function inferItemTheme(item) {
  const text = [item?.pair, item?.caption, item?.filename].filter(Boolean).join(' ');
  const hasDark = DARK_THEME_RE.test(text);
  const hasLight = LIGHT_THEME_RE.test(text);
  if (hasDark && !hasLight) return 'dark';
  if (hasLight && !hasDark) return 'light';
  return null;
}

function inferViewport(orientation, text) {
  if (orientation === 'portrait') return 'mobile';
  if (orientation === 'landscape') return 'desktop';
  const combined = String(text ?? '');
  const isLandscape = LANDSCAPE_TEXT_RE.test(combined);
  const isPortrait = PORTRAIT_TEXT_RE.test(combined);
  if (isLandscape && !isPortrait) return 'desktop';
  if (isPortrait && !isLandscape) return 'mobile';
  return 'unknown';
}

function extractSideAndStem(item) {
  const caption = typeof item?.caption === 'string' ? item.caption.trim() : '';
  let side = null;
  let explicitSide = false;
  if (item?.side === 'before' || item?.side === 'after') {
    side = item.side;
    explicitSide = true;
  } else if (CAPTION_BEFORE_STRICT_RE.test(caption)) {
    side = 'before';
  } else if (CAPTION_AFTER_STRICT_RE.test(caption)) {
    side = 'after';
  }
  const cleaned = side === 'before'
    ? caption.replace(CAPTION_BEFORE_PREFIX_RE, '').trim()
    : side === 'after'
      ? caption.replace(CAPTION_AFTER_PREFIX_RE, '').trim()
      : caption;
  const stem = cleaned.toLowerCase().replace(/[^a-z0-9]+/g, ' ').trim();
  return {
    side,
    explicitSide,
    stem,
    tokens: stemTokens(stem),
    orientation: inferItemOrientation(item),
    theme: inferItemTheme(item),
  };
}

function buildScenarioKey(rawId, caption, pairId) {
  const base = pairId || stripSidePrefix(caption) || rawId || '';
  return String(base)
    .replace(THEME_STRIP_RE, ' ')
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, ' ')
    .trim();
}

function sameSha(a, b) {
  if (!a || !b) return false;
  const na = String(a).trim().toLowerCase();
  const nb = String(b).trim().toLowerCase();
  if (!na || !nb) return false;
  return na === nb || na.startsWith(nb) || nb.startsWith(na);
}

function itemTimeMs(item) {
  return validTime(item?.at) ? timeMs(item.at) : -Infinity;
}

function partitionLatestTimePass(items, gapMs = PASS_GAP_MS) {
  if (items.length <= 1) return { latest: items, earlierCount: 0 };
  const sorted = [...items].sort(compareByTime);
  let splitIdx = 0;
  for (let i = 1; i < sorted.length; i += 1) {
    const prevMs = itemTimeMs(sorted[i - 1]);
    const currMs = itemTimeMs(sorted[i]);
    if (Number.isFinite(prevMs) && Number.isFinite(currMs) && currMs - prevMs > gapMs) {
      splitIdx = i;
    }
  }
  return {
    latest: sorted.slice(splitIdx),
    earlierCount: splitIdx,
  };
}

function isActiveChange(change) {
  return Boolean(change && !['merged', 'rejected', 'closed'].includes(change.state));
}

function isMergedChange(change) {
  return Boolean(change && change.state === 'merged');
}

function activeChangeTimeMs(change) {
  const times = [change?.updatedAt, change?.raisedAt].filter(validTime).map(timeMs);
  return times.length ? Math.max(...times) : -Infinity;
}

function mergedChangeTimeMs(change) {
  if (validTime(change?.approvedAt)) return timeMs(change.approvedAt);
  if (validTime(change?.updatedAt)) return timeMs(change.updatedAt);
  if (validTime(change?.raisedAt)) return timeMs(change.raisedAt);
  return -Infinity;
}

function changeAnchorStartMs(change) {
  if (validTime(change?.raisedAt)) return timeMs(change.raisedAt);
  if (validTime(change?.updatedAt)) return timeMs(change.updatedAt);
  return null;
}

function resolveChangeHeadSha(item, targetChangeId, itemChangeMap) {
  if (!targetChangeId || !item?.id) return null;
  return itemChangeMap.get(item.id)?.get(targetChangeId) ?? null;
}

function buildDualCaptions(beforeItem, afterItem) {
  const rawBefore = typeof beforeItem?.caption === 'string' ? beforeItem.caption.trim() : '';
  const rawAfter = typeof afterItem?.caption === 'string' ? afterItem.caption.trim() : '';
  const beforeCaption = stripSidePrefix(rawBefore) || rawBefore || null;
  const afterCaption = stripSidePrefix(rawAfter) || rawAfter || null;
  const hasDistinctCaptions = Boolean(
    beforeCaption
    && afterCaption
    && normalizeCaptionText(beforeCaption) !== normalizeCaptionText(afterCaption),
  );
  const caption = afterCaption || beforeCaption || '';
  return { caption, beforeCaption, afterCaption, hasDistinctCaptions };
}

function cleanScenarioLabelText(text, stripThemeWords) {
  let out = stripSidePrefix(text);
  if (stripThemeWords) {
    out = out.replace(THEME_STRIP_RE, ' ');
  }
  out = out
    .replace(/[\s·—–-]+$/g, '')
    .replace(/^[\s·—–-]+/g, '')
    .replace(/\s{2,}/g, ' ')
    .trim();
  return out;
}

function assignConciseScenarioLabels(scenarios) {
  const rawLabels = scenarios.map(scenario => {
    const hasBothThemes = Boolean(scenario.variants?.light && scenario.variants?.dark);
    const cleaned = cleanScenarioLabelText(scenario.caption, hasBothThemes);
    if (cleaned) return cleaned;
    if (scenario.viewport === 'desktop') return 'Desktop';
    if (scenario.viewport === 'mobile') return 'Mobile';
    return scenario.kind === 'video' ? 'Walkthrough' : 'Overview';
  });

  if (scenarios.length > 1) {
    const wordLists = rawLabels.map(label => label.split(/\s+/).filter(Boolean));
    let prefixLen = 0;
    const minWords = Math.min(...wordLists.map(w => w.length));
    while (prefixLen < minWords - 1) {
      const candidate = wordLists[0][prefixLen].toLowerCase();
      if (wordLists.every(w => w[prefixLen].toLowerCase() === candidate)) {
        prefixLen += 1;
      } else {
        break;
      }
    }
    if (prefixLen > 0) {
      const trimmed = wordLists.map(w => w.slice(prefixLen).join(' ').replace(/^[:—–·-]\s*/, '').trim());
      if (trimmed.every(label => label.length >= 3)) {
        return scenarios.map((scenario, idx) => ({
          ...scenario,
          label: capitalize(trimmed[idx]),
        }));
      }
    }
  }

  return scenarios.map((scenario, idx) => ({
    ...scenario,
    label: rawLabels[idx],
  }));
}

function kindRank(kind) {
  if (kind === 'before_after') return 0;
  if (kind === 'single') return 1;
  return 2;
}

function greedyMatchBeforeAfter(images) {
  const befores = [];
  const afters = [];
  const neutral = [];

  for (const item of images) {
    const info = extractSideAndStem(item);
    if (info.side === 'before') {
      befores.push({ item, info });
    } else if (info.side === 'after') {
      afters.push({ item, info });
    } else {
      neutral.push(item);
    }
  }

  if (!befores.length || !afters.length) {
    return { matched: [], unmatched: images };
  }

  const edges = [];
  for (let bi = 0; bi < befores.length; bi += 1) {
    for (let ai = 0; ai < afters.length; ai += 1) {
      const b = befores[bi];
      const a = afters[ai];
      const orientationOk = b.info.orientation === a.info.orientation
        || b.info.orientation === 'unknown'
        || a.info.orientation === 'unknown';
      const themeOk = b.info.theme === a.info.theme
        || b.info.theme === null
        || a.info.theme === null;
      if (!orientationOk || !themeOk) continue;

      const exactStem = Boolean(b.info.stem && a.info.stem && b.info.stem === a.info.stem);
      const sim = exactStem ? 1 : jaccardSimilarity(b.info.tokens, a.info.tokens);
      const bothExplicit = b.info.explicitSide && a.info.explicitSide;
      const singlePairFallback = befores.length === 1 && afters.length === 1;
      const minSim = bothExplicit ? 0.25 : 0.35;

      if (!exactStem && sim < minSim && !singlePairFallback) continue;

      const exactBonus = (b.info.orientation === a.info.orientation && b.info.orientation !== 'unknown' ? 0.05 : 0)
        + (b.info.theme === a.info.theme && b.info.theme !== null ? 0.05 : 0);
      const timeDist = Math.abs(itemTimeMs(a.item) - itemTimeMs(b.item));
      edges.push({ bi, ai, score: sim + exactBonus, timeDist });
    }
  }

  edges.sort((x, y) => {
    if (y.score !== x.score) return y.score - x.score;
    return x.timeDist - y.timeDist;
  });

  const usedB = new Set();
  const usedA = new Set();
  const matched = [];
  for (const edge of edges) {
    if (usedB.has(edge.bi) || usedA.has(edge.ai)) continue;
    usedB.add(edge.bi);
    usedA.add(edge.ai);
    const before = befores[edge.bi].item;
    const after = afters[edge.ai].item;
    matched.push({
      id: `${before.id}:${after.id}`,
      pairId: null,
      before,
      after,
    });
  }

  const unmatched = [
    ...befores.filter((_, idx) => !usedB.has(idx)).map(entry => entry.item),
    ...afters.filter((_, idx) => !usedA.has(idx)).map(entry => entry.item),
    ...neutral,
  ];
  return { matched, unmatched };
}

function collapseLightDarkVariants(rawScenarios, activeTheme) {
  const buckets = new Map();
  const bucketOrder = [];

  for (const scenario of rawScenarios) {
    const canKey = scenario.scenarioKey !== '' || rawScenarios.length <= 2;
    const key = canKey
      ? `${scenario.scenarioKey}|${scenario.kind}|${scenario.viewport}`
      : `raw:${scenario.id}`;
    if (!buckets.has(key)) {
      buckets.set(key, []);
      bucketOrder.push(key);
    }
    buckets.get(key).push(scenario);
  }

  const collapsed = [];
  const preferred = activeTheme === 'dark' ? 'dark' : 'light';

  for (const key of bucketOrder) {
    const group = buckets.get(key);
    const lights = group.filter(s => s.theme === 'light');
    const darks = group.filter(s => s.theme === 'dark');
    const unthemed = group.filter(s => s.theme === null);

    if (lights.length === 1 && darks.length === 1 && unthemed.length === 0) {
      const lightScenario = lights[0];
      const darkScenario = darks[0];
      const primary = preferred === 'dark' ? darkScenario : lightScenario;
      const toVariant = s => ({
        id: s.id,
        caption: s.caption,
        beforeCaption: s.beforeCaption,
        afterCaption: s.afterCaption,
        hasDistinctCaptions: s.hasDistinctCaptions,
        ...(s.before ? { before: s.before } : {}),
        ...(s.after ? { after: s.after } : {}),
        ...(s.tile ? { tile: s.tile } : {}),
        at: s.at,
        orientation: s.orientation,
        theme: s.theme,
        headSha: s.headSha,
      });
      collapsed.push({
        id: `${lightScenario.scenarioKey || primary.id}:${primary.viewport}`,
        scenarioKey: primary.scenarioKey,
        label: primary.caption,
        kind: primary.kind,
        viewport: primary.viewport,
        orientation: primary.orientation,
        theme: null,
        at: primary.at,
        latestMs: Math.max(lightScenario.latestMs, darkScenario.latestMs),
        caption: primary.caption,
        beforeCaption: primary.beforeCaption,
        afterCaption: primary.afterCaption,
        hasDistinctCaptions: primary.hasDistinctCaptions,
        ...(primary.before ? { before: primary.before } : {}),
        ...(primary.after ? { after: primary.after } : {}),
        ...(primary.tile ? { tile: primary.tile } : {}),
        variants: {
          light: toVariant(lightScenario),
          dark: toVariant(darkScenario),
        },
      });
    } else {
      for (const s of group) {
        collapsed.push({
          id: s.id,
          scenarioKey: s.scenarioKey,
          label: s.caption,
          kind: s.kind,
          viewport: s.viewport,
          orientation: s.orientation,
          theme: s.theme,
          at: s.at,
          latestMs: s.latestMs,
          caption: s.caption,
          beforeCaption: s.beforeCaption,
          afterCaption: s.afterCaption,
          hasDistinctCaptions: s.hasDistinctCaptions,
          ...(s.before ? { before: s.before } : {}),
          ...(s.after ? { after: s.after } : {}),
          ...(s.tile ? { tile: s.tile } : {}),
        });
      }
    }
  }

  return collapsed;
}

/**
 * Whether an HTML page is one side of a comparison made for a change, so As-built shows it as it shows a
 * screenshot: it is evidence on a change, and its `side`, or else its caption, says before or after. Every other
 * page stays out: reports (`isExcludedVisualArtifact`), pages that name no side, and pages on no change.
 */
function isPicturePage(item) {
  return item.kind === 'html'
    && Array.isArray(item.changes) && item.changes.length > 0
    && !isExcludedVisualArtifact(item)
    && extractSideAndStem(item).side !== null;
}

/**
 * Derive the latest visual aids (Proposed UX + change-scoped As-built UX gallery) from `thread.media`,
 * strictly excluding `evidence.html`, HTML verification reports, and standalone HTML posters from As-built.
 * The only HTML As-built shows is a before or after page on a change (`isPicturePage`).
 */
export function deriveVisualAids(thread, options = {}) {
  const rawMedia = Array.isArray(thread?.media) ? thread.media.filter(Boolean) : [];
  const usable = rawMedia.filter(item => !isExcludedVisualArtifact(item) && mediaTile(item) !== null);
  const mediaById = new Map(rawMedia.map(item => [item.id, item]));
  const activeTheme = options?.theme === 'dark' || options?.theme === 'light' ? options.theme : null;
  const entries = flatConversation(thread);

  // Capture media explicitly linked from comments classified as `proposed_ux`.
  const explicitProposedIds = new Set();
  for (const entry of entries) {
    if (classifyCommentMilestone(entry, mediaById) === 'proposed_ux') {
      for (const id of entryMediaIds(entry)) explicitProposedIds.add(id);
    }
  }

  const proposedCandidates = usable
    .filter(item => classifyMediaMilestone(item) === 'proposed_ux' || explicitProposedIds.has(item.id))
    .sort(compareByTime);
  const latestProposed = proposedCandidates.at(-1) ?? null;

  const proposed = latestProposed
    ? {
        mode: 'single',
        label: 'Proposed UX',
        badge: latestProposed.kind === 'html' ? 'Prototype' : latestProposed.kind === 'video' ? 'Video' : 'Mockup',
        caption: latestProposed.caption.trim(),
        tile: mediaTile(latestProposed).image,
        at: latestProposed.at ?? null,
      }
    : null;

  // 1. As-built artifact filtering: exclude HTML other than picture pages, excluded artifacts, proposed_ux items,
  //    and images referenced as `posterId` of an excluded HTML item (only when standalone).
  const excludedHtmlPosterIds = new Set(
    rawMedia
      .filter(item => item.kind === 'html' && isExcludedVisualArtifact(item) && typeof item.posterId === 'string' && item.posterId)
      .map(item => item.posterId),
  );

  const asBuiltCandidates = rawMedia.filter(item => {
    if (item.kind === 'html' && !isPicturePage(item)) return false;
    if (isExcludedVisualArtifact(item)) return false;
    if (mediaTile(item) === null) return false;
    if (
      excludedHtmlPosterIds.has(item.id)
      && !item.side
      && !item.pair
      && item.source !== 'walkthrough'
    ) {
      return false;
    }
    if (item.id === latestProposed?.id) return false;
    if (classifyMediaMilestone(item) === 'proposed_ux' || explicitProposedIds.has(item.id)) return false;
    return true;
  });

  if (asBuiltCandidates.length === 0) {
    return {
      proposed,
      asBuilt: null,
      totalMediaCount: usable.length,
    };
  }

  // 2. Change ownership resolver: item.changes -> item.changeId/item.target -> about.kind === 'change' comments -> unlinked fallback.
  const itemChangeMap = new Map();
  const linkItemToChange = (mediaId, changeId, headSha = null) => {
    if (!mediaId || !changeId) return;
    let map = itemChangeMap.get(mediaId);
    if (!map) {
      map = new Map();
      itemChangeMap.set(mediaId, map);
    }
    const cleanSha = typeof headSha === 'string' && headSha.trim() ? headSha.trim() : null;
    if (!map.has(changeId) || (cleanSha && !map.get(changeId))) {
      map.set(changeId, cleanSha);
    }
  };

  for (const item of asBuiltCandidates) {
    if (Array.isArray(item.changes)) {
      for (const link of item.changes) {
        if (link && typeof link.changeId === 'string' && link.changeId) {
          linkItemToChange(item.id, link.changeId, link.headSha ?? null);
        }
      }
    }
    const directChangeId = item.changeId
      || (typeof item.target === 'string' && item.target.startsWith('change:') ? item.target.slice('change:'.length) : null);
    if (directChangeId) {
      linkItemToChange(item.id, directChangeId, item.headSha ?? null);
    }
  }

  for (const entry of entries) {
    if (entry.kind !== 'comment' || entry.about?.kind !== 'change' || !entry.about.id) continue;
    for (const id of entryMediaIds(entry)) {
      linkItemToChange(id, entry.about.id, null);
    }
  }

  const unlinkedCandidates = asBuiltCandidates.filter(item => (itemChangeMap.get(item.id)?.size ?? 0) === 0);

  // 3. Target change precedence:
  //    (1) Latest active change with usable media (explicit or unlinked from raisedAt - 2m onward)
  //    (2) Else latest merged change with usable explicit media (+ hasNewerActiveChangeWithoutMedia)
  //    (3) Else fallback to latest thread media upload pass (15-min window)
  const sourceChanges = Array.isArray(thread?.teamWork?.sourceChanges)
    ? thread.teamWork.sourceChanges.filter(Boolean)
    : [];
  const indexedChanges = sourceChanges.map((change, index) => ({ change, index }));
  const activeChanges = indexedChanges
    .filter(({ change }) => isActiveChange(change))
    .sort((a, b) => {
      const diff = activeChangeTimeMs(b.change) - activeChangeTimeMs(a.change);
      return diff !== 0 ? diff : b.index - a.index;
    });
  const mergedChanges = indexedChanges
    .filter(({ change }) => isMergedChange(change))
    .sort((a, b) => {
      const diff = mergedChangeTimeMs(b.change) - mergedChangeTimeMs(a.change);
      return diff !== 0 ? diff : b.index - a.index;
    });

  const mediaForActiveChange = change => {
    const explicit = asBuiltCandidates.filter(item => itemChangeMap.get(item.id)?.has(change.id));
    const anchorMs = changeAnchorStartMs(change);
    const unlinked = anchorMs !== null
      ? unlinkedCandidates.filter(item => validTime(item.at) && timeMs(item.at) >= anchorMs - CHANGE_MEDIA_WINDOW_BEFORE_MS)
      : [];
    const seen = new Set();
    const out = [];
    for (const item of [...explicit, ...unlinked]) {
      if (seen.has(item.id)) continue;
      seen.add(item.id);
      out.push(item);
    }
    return out;
  };

  const mediaForMergedChange = change =>
    asBuiltCandidates.filter(item => itemChangeMap.get(item.id)?.has(change.id));

  let selectedChange = null;
  let scopedItems = [];
  let hasNewerActiveChangeWithoutMedia = false;

  for (const { change } of activeChanges) {
    const items = mediaForActiveChange(change);
    if (items.length > 0) {
      selectedChange = change;
      scopedItems = items;
      break;
    }
  }

  if (!selectedChange) {
    for (const { change } of mergedChanges) {
      const items = mediaForMergedChange(change);
      if (items.length > 0) {
        selectedChange = change;
        scopedItems = items;
        const mergedMs = mergedChangeTimeMs(change);
        hasNewerActiveChangeWithoutMedia = activeChanges.some(({ change: act }) => {
          const actMs = activeChangeTimeMs(act);
          if (!Number.isFinite(actMs) || !Number.isFinite(mergedMs)) return true;
          return actMs >= mergedMs;
        });
        break;
      }
    }
  }

  if (!selectedChange) {
    scopedItems = asBuiltCandidates;
  }

  const targetChange = selectedChange
    ? {
        id: selectedChange.id,
        state: selectedChange.state,
        isActive: isActiveChange(selectedChange),
        isMerged: isMergedChange(selectedChange),
        title: (typeof selectedChange.title === 'string' && selectedChange.title.trim())
          || (typeof selectedChange.subject === 'string' && selectedChange.subject.trim())
          || null,
        branch: (typeof selectedChange.sourceBranch === 'string' && selectedChange.sourceBranch.trim())
          || (typeof selectedChange.branch === 'string' && selectedChange.branch.trim())
          || null,
        headSha: typeof selectedChange.headSha === 'string' && selectedChange.headSha.trim()
          ? selectedChange.headSha.trim()
          : null,
      }
    : null;

  // 4. Multi-pass dedup & freshness.
  let earlierMediaCount = 0;
  let workingItems = scopedItems;

  if (!targetChange) {
    const { latest, earlierCount } = partitionLatestTimePass(scopedItems, PASS_GAP_MS);
    workingItems = latest;
    earlierMediaCount += earlierCount;
  }

  // Explicit `pair` items: keep latest `before` and latest `after` per `pair` (NO 2-minute cutoff).
  const byPair = new Map();
  const nonPairItems = [];
  for (const item of workingItems) {
    if (item.kind !== 'video' && item.pair && (item.side === 'before' || item.side === 'after')) {
      const bucket = byPair.get(item.pair) ?? { id: item.pair, befores: [], afters: [] };
      if (item.side === 'before') bucket.befores.push(item);
      else bucket.afters.push(item);
      byPair.set(item.pair, bucket);
    } else {
      nonPairItems.push(item);
    }
  }

  const explicitPairs = [];
  const standalonePool = [...nonPairItems];
  for (const bucket of byPair.values()) {
    if (bucket.befores.length > 0 && bucket.afters.length > 0) {
      const sortedBefores = [...bucket.befores].sort(compareByTime);
      const sortedAfters = [...bucket.afters].sort(compareByTime);
      earlierMediaCount += (sortedBefores.length - 1) + (sortedAfters.length - 1);
      explicitPairs.push({
        id: bucket.id,
        pairId: bucket.id,
        before: sortedBefores.at(-1),
        after: sortedAfters.at(-1),
      });
    } else {
      standalonePool.push(...bucket.befores, ...bucket.afters);
    }
  }

  // Standalone items: if non-null headSha is present for targetChange.id, partition strictly by headSha;
  // fall back to 15-min gap only when headSha is null.
  let latestStandalone = standalonePool;
  if (targetChange && standalonePool.length > 1) {
    const withSha = standalonePool.map(item => ({
      item,
      sha: resolveChangeHeadSha(item, targetChange.id, itemChangeMap),
    }));
    const hasAnySha = withSha.some(entry => entry.sha !== null);
    if (hasAnySha) {
      const shaBuckets = new Map();
      for (const entry of withSha) {
        const key = entry.sha ?? '__untagged__';
        const bucket = shaBuckets.get(key) ?? { sha: entry.sha, items: [], maxMs: -Infinity };
        bucket.items.push(entry.item);
        const ms = itemTimeMs(entry.item);
        if (ms > bucket.maxMs) bucket.maxMs = ms;
        shaBuckets.set(key, bucket);
      }
      let chosenKey = null;
      if (targetChange.headSha) {
        for (const [key, bucket] of shaBuckets.entries()) {
          if (bucket.sha && sameSha(bucket.sha, targetChange.headSha)) {
            chosenKey = key;
            break;
          }
        }
      }
      if (!chosenKey) {
        let bestMs = -Infinity;
        for (const [key, bucket] of shaBuckets.entries()) {
          if (bucket.sha && bucket.maxMs >= bestMs) {
            bestMs = bucket.maxMs;
            chosenKey = key;
          }
        }
      }
      if (chosenKey) {
        const chosen = shaBuckets.get(chosenKey);
        latestStandalone = chosen.items;
        earlierMediaCount += standalonePool.length - chosen.items.length;
      }
    } else {
      const { latest, earlierCount } = partitionLatestTimePass(standalonePool, PASS_GAP_MS);
      latestStandalone = latest;
      earlierMediaCount += earlierCount;
    }
  }

  // Freshness hint (capturedAtSha vs branchHeadSha).
  const primaryItems = [
    ...explicitPairs.flatMap(pair => [pair.before, pair.after]),
    ...latestStandalone,
  ];
  let capturedAtSha = null;
  if (targetChange) {
    const shaItems = primaryItems
      .map(item => ({ item, sha: resolveChangeHeadSha(item, targetChange.id, itemChangeMap) }))
      .filter(entry => entry.sha !== null)
      .sort((a, b) => compareByTime(a.item, b.item));
    capturedAtSha = shaItems.at(-1)?.sha ?? null;
  }
  const branchHeadSha = targetChange?.headSha ?? null;
  const isStale = Boolean(
    targetChange?.isActive
    && capturedAtSha
    && branchHeadSha
    && !sameSha(capturedAtSha, branchHeadSha),
  );

  // 5. Unified Scenario Builder: explicit pairs + greedy 1:1 matched pairs + standalone images + videos.
  const standaloneImages = latestStandalone.filter(item => item.kind !== 'video');
  const standaloneVideos = latestStandalone.filter(item => item.kind === 'video');
  const { matched: inferredPairs, unmatched: singleImages } = greedyMatchBeforeAfter(standaloneImages);

  const rawScenarios = [];

  for (const pair of [...explicitPairs, ...inferredPairs]) {
    const beforeTile = mediaTile(pair.before)?.image;
    const afterTile = mediaTile(pair.after)?.image;
    if (!beforeTile || !afterTile) continue;
    const orientation = inferPairOrientation(pair);
    const theme = inferPairTheme(pair);
    const { caption, beforeCaption, afterCaption, hasDistinctCaptions } = buildDualCaptions(pair.before, pair.after);
    const viewport = inferViewport(orientation, [pair.pairId, pair.after.caption, pair.before.caption].filter(Boolean).join(' '));
    const latestMs = pairLatestTimeMs(pair);
    const pairSha = resolveChangeHeadSha(pair.after, targetChange?.id, itemChangeMap)
      ?? resolveChangeHeadSha(pair.before, targetChange?.id, itemChangeMap);
    rawScenarios.push({
      id: pair.id,
      scenarioKey: buildScenarioKey(pair.id, caption, pair.pairId),
      kind: 'before_after',
      viewport,
      orientation,
      theme,
      at: pair.after.at ?? pair.before.at ?? null,
      latestMs,
      caption,
      beforeCaption,
      afterCaption,
      hasDistinctCaptions,
      before: beforeTile,
      after: afterTile,
      headSha: pairSha,
    });
  }

  for (const item of singleImages) {
    const tile = mediaTile(item)?.image;
    if (!tile) continue;
    const orientation = inferItemOrientation(item);
    const theme = inferItemTheme(item);
    const caption = item.caption.trim();
    const viewport = inferViewport(orientation, caption);
    rawScenarios.push({
      id: item.id,
      scenarioKey: buildScenarioKey(item.id, caption, null),
      kind: 'single',
      viewport,
      orientation,
      theme,
      at: item.at ?? null,
      latestMs: itemTimeMs(item),
      caption,
      beforeCaption: null,
      afterCaption: null,
      hasDistinctCaptions: false,
      tile,
      headSha: resolveChangeHeadSha(item, targetChange?.id, itemChangeMap),
    });
  }

  for (const item of standaloneVideos) {
    const tile = mediaTile(item)?.image;
    if (!tile) continue;
    const orientation = inferItemOrientation(item);
    const theme = inferItemTheme(item);
    const caption = item.caption.trim();
    const viewport = inferViewport(orientation, caption);
    rawScenarios.push({
      id: item.id,
      scenarioKey: buildScenarioKey(item.id, caption, null),
      kind: 'video',
      viewport,
      orientation,
      theme,
      at: item.at ?? null,
      latestMs: itemTimeMs(item),
      caption,
      beforeCaption: null,
      afterCaption: null,
      hasDistinctCaptions: false,
      tile,
      headSha: resolveChangeHeadSha(item, targetChange?.id, itemChangeMap),
    });
  }

  if (rawScenarios.length === 0) {
    return {
      proposed,
      asBuilt: null,
      totalMediaCount: usable.length,
    };
  }

  // 6. Collapse Light & Dark siblings sharing (scenarioKey, kind, viewport) when bucket has 1 light + 1 dark.
  const collapsed = collapseLightDarkVariants(rawScenarios, activeTheme)
    .sort((a, b) => {
      const kDiff = kindRank(a.kind) - kindRank(b.kind);
      if (kDiff !== 0) return kDiff;
      const oDiff = orientationRank(a.orientation) - orientationRank(b.orientation);
      if (oDiff !== 0) return oDiff;
      const tDiff = themeRank(a.theme, activeTheme) - themeRank(b.theme, activeTheme);
      if (tDiff !== 0) return tDiff;
      if (a.latestMs !== b.latestMs) return b.latestMs - a.latestMs;
      return String(a.id).localeCompare(String(b.id));
    })
    .map(({ latestMs: _latestMs, ...scenario }) => scenario);

  const scenarios = assignConciseScenarioLabels(collapsed);
  const latestAt = scenarios
    .map(s => s.at)
    .filter(validTime)
    .reduce((best, at) => (!best || timeMs(at) > timeMs(best) ? at : best), null);

  const label = targetChange?.isActive ? 'Built on this branch' : 'As-built UX';
  const badge = targetChange?.isActive
    ? (targetChange.branch || 'Branch')
    : targetChange?.isMerged
      ? 'Merged'
      : 'Verified';

  return {
    proposed,
    asBuilt: {
      mode: 'gallery',
      label,
      badge,
      targetChange,
      hasNewerActiveChangeWithoutMedia,
      capturedAtSha,
      branchHeadSha,
      isStale,
      earlierMediaCount,
      scenarios,
      at: latestAt,
    },
    totalMediaCount: usable.length,
  };
}

/**
 * Associate each milestone with its related visual media/artifacts (screenshots, videos,
 * HTML prototypes) so clicking a milestone row can expand an inline borderless preview drawer.
 * Strictly excludes `evidence.html` and HTML verification reports.
 */
export function deriveMilestoneArtifacts(thread, milestones = []) {
  const result = {};
  const list = Array.isArray(milestones) ? milestones : [];
  if (!thread || !list.length) return result;

  const rawMedia = Array.isArray(thread.media) ? thread.media.filter(Boolean) : [];
  const usable = rawMedia.filter(item => !isExcludedVisualArtifact(item) && mediaTile(item) !== null);
  if (!usable.length) return result;

  const usableById = new Map(usable.map(item => [item.id, item]));
  const pairMap = new Map();
  for (const item of usable) {
    if (!item.pair) continue;
    const group = pairMap.get(item.pair) ?? [];
    group.push(item);
    pairMap.set(item.pair, group);
  }

  const expandWithPairs = items => {
    const seen = new Set();
    const out = [];
    const add = item => {
      if (!item || seen.has(item.id) || !usableById.has(item.id)) return;
      seen.add(item.id);
      out.push(item);
    };
    for (const item of items) {
      if (item?.pair && pairMap.has(item.pair)) {
        const partners = [...pairMap.get(item.pair)].sort((a, b) => {
          if (a.side === 'before' && b.side === 'after') return -1;
          if (a.side === 'after' && b.side === 'before') return 1;
          return compareByTime(a, b);
        });
        for (const partner of partners) add(partner);
      } else {
        add(item);
      }
    }
    return out.map(item => mediaTile(item)?.image).filter(Boolean);
  };

  const entries = flatConversation(thread);
  const entryById = new Map(entries.filter(entry => entry?.entryId).map(entry => [entry.entryId, entry]));

  // Precompute change-linked media: explicit `about.kind === 'change'` comments, explicit
  // `changeId`/`target`, and closest-window fallback for unlinked media.
  const sourceChanges = Array.isArray(thread.teamWork?.sourceChanges)
    ? thread.teamWork.sourceChanges.filter(Boolean)
    : [];
  const changeById = new Map(sourceChanges.map(change => [change.id, change]));
  const mediaLinkedToComment = new Set();
  const explicitChangeMedia = new Map();

  for (const entry of entries) {
    if (entry.kind !== 'comment') continue;
    const ids = entryMediaIds(entry).filter(id => usableById.has(id));
    for (const id of ids) mediaLinkedToComment.add(id);
    if (entry.about?.kind === 'change' && entry.about.id && ids.length > 0) {
      const bucket = explicitChangeMedia.get(entry.about.id) ?? [];
      for (const id of ids) bucket.push(usableById.get(id));
      explicitChangeMedia.set(entry.about.id, bucket);
    }
  }

  const mediaLinkedToChange = new Set();
  for (const item of usable) {
    if (Array.isArray(item.changes)) {
      for (const link of item.changes) {
        if (link && typeof link.changeId === 'string' && link.changeId) {
          const bucket = explicitChangeMedia.get(link.changeId) ?? [];
          bucket.push(item);
          explicitChangeMedia.set(link.changeId, bucket);
          mediaLinkedToChange.add(item.id);
        }
      }
    }
    const linkedChangeId = item.changeId
      || (typeof item.target === 'string' && item.target.startsWith('change:') ? item.target.slice('change:'.length) : null);
    if (linkedChangeId) {
      const bucket = explicitChangeMedia.get(linkedChangeId) ?? [];
      bucket.push(item);
      explicitChangeMedia.set(linkedChangeId, bucket);
      mediaLinkedToChange.add(item.id);
    }
  }

  // Assign remaining unlinked as-built / screenshot media to the single closest change window.
  const changeMilestones = list.filter(item => item.kind === 'change' && item.target?.type === 'change');
  const windowChangeMedia = new Map();
  if (changeMilestones.length > 0) {
    const changeWindows = changeMilestones
      .map(milestone => {
        const change = changeById.get(milestone.target.id);
        const startAt = change?.raisedAt ?? milestone.at;
        const endAt = change?.approvedAt ?? change?.updatedAt ?? milestone.at ?? startAt;
        if (!validTime(startAt) && !validTime(endAt)) return null;
        const startMs = validTime(startAt) ? timeMs(startAt) : timeMs(endAt);
        const endMs = validTime(endAt) ? timeMs(endAt) : startMs;
        return {
          id: milestone.target.id,
          minMs: Math.min(startMs, endMs) - CHANGE_MEDIA_WINDOW_BEFORE_MS,
          maxMs: Math.max(startMs, endMs) + CHANGE_MEDIA_WINDOW_AFTER_MS,
          anchorMs: endMs,
        };
      })
      .filter(Boolean);

    for (const item of usable) {
      if (mediaLinkedToComment.has(item.id) || mediaLinkedToChange.has(item.id) || !validTime(item.at)) continue;
      if (classifyMediaMilestone(item) === 'proposed_ux') continue;
      const itemMs = timeMs(item.at);
      let best = null;
      let bestDist = Infinity;
      for (const win of changeWindows) {
        if (itemMs >= win.minMs && itemMs <= win.maxMs) {
          const dist = Math.abs(itemMs - win.anchorMs);
          if (dist < bestDist) {
            best = win;
            bestDist = dist;
          }
        }
      }
      if (best) {
        const bucket = windowChangeMedia.get(best.id) ?? [];
        bucket.push(item);
        windowChangeMedia.set(best.id, bucket);
      }
    }
  }

  for (const milestone of list) {
    let matched = [];

    if (milestone.target?.type === 'message') {
      const entryId = milestone.key.startsWith('comment:')
        ? milestone.key.slice('comment:'.length)
        : milestone.target.id.startsWith('entry:')
          ? milestone.target.id.slice('entry:'.length)
          : milestone.target.id;
      const entry = entryById.get(entryId);
      if (entry) {
        matched = entryMediaIds(entry).map(id => usableById.get(id)).filter(Boolean);
      }
    } else if (milestone.target?.type === 'media') {
      const cardKey = milestone.target.cardKey ?? '';
      if (cardKey.startsWith('walkthrough:')) {
        const generation = cardKey.slice('walkthrough:'.length);
        matched = usable.filter(item => item.source === 'walkthrough' && String(item.generation ?? '') === generation);
      } else {
        const primary = usableById.get(milestone.target.mediaId);
        if (primary) {
          const primaryMs = validTime(primary.at) ? timeMs(primary.at) : null;
          const kind = classifyMediaMilestone(primary);
          matched = usable.filter(item =>
            item.id === primary.id
            || (primary.pair && item.pair === primary.pair)
            || (primaryMs !== null
              && validTime(item.at)
              && !mediaLinkedToComment.has(item.id)
              && mediaActorKey(item) === mediaActorKey(primary)
              && item.source !== 'walkthrough'
              && classifyMediaMilestone(item) === kind
              && Math.abs(timeMs(item.at) - primaryMs) <= GROUP_WINDOW_MS),
          );
        }
      }
    } else if (milestone.kind === 'change' && milestone.target?.type === 'change') {
      matched = [
        ...(explicitChangeMedia.get(milestone.target.id) ?? []),
        ...(windowChangeMedia.get(milestone.target.id) ?? []),
      ];
    }

    const tiles = expandWithPairs(matched);
    if (tiles.length > 0) {
      result[milestone.key] = tiles;
    }
  }

  return result;
}

const normalizeForCompare = text => stripMediaMarks(text).replace(/\s+/g, ' ').replace(/[.。]$/, '').toLowerCase();

function isAutomatedAuthor(author) {
  const name = String(author ?? '').trim();
  if (!name) return false;
  return name === 'Chief'
    || name === 'System'
    || name.startsWith('Delivery sandbox')
    || name.startsWith('Release check');
}

/**
 * Derive real human comments for the inline Discussion section in Overview.
 * Combines human-authored comments from `exchangeMessages(thread)` and `thread.messages`,
 * skipping automated agent/delivery-sandbox/system entries and any opening message already
 * shown verbatim in Context.
 */
export function deriveHumanComments(thread) {
  if (!thread || typeof thread !== 'object') return [];

  const contextSummary = normalizeForCompare(deriveThreadContext(thread).summary);
  const rawMedia = Array.isArray(thread.media) ? thread.media.filter(Boolean) : [];
  const usableMediaById = new Map(
    rawMedia
      .filter(item => !isExcludedVisualArtifact(item) && mediaTile(item) !== null)
      .map(item => [item.id, item]),
  );

  // Build set of automated conversation entry IDs (`entry.data?.agent` set).
  const automatedEntryIds = new Set();
  for (const entry of flatConversation(thread)) {
    if (entry?.entryId && entry.data?.agent) {
      automatedEntryIds.add(`entry:${entry.entryId}`);
    }
  }

  const resolveTiles = mediaIds => (Array.isArray(mediaIds) ? mediaIds : [])
    .map(id => usableMediaById.get(id))
    .filter(Boolean)
    .map(item => mediaTile(item)?.image)
    .filter(Boolean);

  const seen = new Set();
  const comments = [];

  // 1. Exchange messages (comments on the thread/changes/proposals and teammate messages).
  for (const message of exchangeMessages(thread)) {
    if (!message || seen.has(message.id)) continue;
    if (automatedEntryIds.has(message.id) || isAutomatedAuthor(message.author)) continue;
    const text = stripMediaMarks(message.text);
    const tiles = resolveTiles(message.mediaIds);
    if (!text && !tiles.length) continue;
    seen.add(message.id);
    comments.push({
      id: message.id,
      author: message.author || 'A teammate',
      authorId: message.authorId ?? null,
      text,
      at: validTime(message.at) ? message.at : null,
      about: message.about ?? null,
      outgoing: Boolean(message.outgoing),
      tiles,
    });
  }

  // 2. Human messages directly on `thread.messages` (excluding Chief's opening line and Context verbatim duplicate).
  const directMessages = shownMessages(thread, Array.isArray(thread.messages) ? thread.messages : []);
  const firstMessageId = thread.messages?.[0]?.id ?? null;
  const viewerId = thread.viewerId ?? null;

  for (const message of directMessages) {
    if (!message || message.assistant || message.system) continue;
    if (isAutomatedAuthor(message.author)) continue;
    if (String(message.operationId ?? '').startsWith('delegate-thread:')) continue;
    const id = message.id || `msg:${message.at ?? comments.length}`;
    if (seen.has(id)) continue;

    const text = stripMediaMarks(message.text);
    const tiles = resolveTiles(message.mediaIds);
    if (!text && !tiles.length) continue;

    // Skip the opening message when it is already displayed verbatim as the Context summary (and has no attached media).
    if (message.id === firstMessageId && !tiles.length && contextSummary && normalizeForCompare(text) === contextSummary) {
      continue;
    }

    seen.add(id);
    comments.push({
      id,
      author: message.author || 'A teammate',
      authorId: message.authorId ?? null,
      text,
      at: validTime(message.at) ? message.at : null,
      about: null,
      outgoing: Boolean(viewerId && message.authorId === viewerId),
      tiles,
    });
  }

  return comments.sort(compareByTime);
}
