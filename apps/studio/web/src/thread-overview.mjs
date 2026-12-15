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
    const settled = mergedChanges > 0
      ? `${plural(mergedChanges, 'change')} merged`
      : `${plural(doneMilestones.length, 'milestone')} settled`;
    return {
      tone: 'done',
      sentence: doneMilestones.length > 0 || mergedChanges > 0
        ? `Thread closed — ${settled}.`
        : 'Thread closed.',
    };
  }

  const remainingParts = [];
  if (pendingChanges > 0) remainingParts.push(`${plural(pendingChanges, 'change')} awaiting review`);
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

function findLatestBeforeAfterPairs(items, activeTheme = null) {
  const images = items.filter(item => item.kind === 'image');
  if (images.length < 2) return [];

  // 1. Explicit `pair` identifier matching a `before` and `after` image.
  const byPair = new Map();
  for (const item of images) {
    if (!item.pair || (item.side !== 'before' && item.side !== 'after')) continue;
    const bucket = byPair.get(item.pair) ?? { id: item.pair, before: null, after: null };
    if (item.side === 'before' && (!bucket.before || compareByTime(bucket.before, item) <= 0)) {
      bucket.before = item;
    }
    if (item.side === 'after' && (!bucket.after || compareByTime(bucket.after, item) <= 0)) {
      bucket.after = item;
    }
    byPair.set(item.pair, bucket);
  }
  const explicitPairs = [...byPair.values()].filter(pair => pair.before && pair.after);

  let candidatePairs = [];
  if (explicitPairs.length > 0) {
    const latestMs = Math.max(...explicitPairs.map(pairLatestTimeMs));
    candidatePairs = Number.isFinite(latestMs)
      ? explicitPairs.filter(pair => {
          const ms = pairLatestTimeMs(pair);
          return Number.isFinite(ms) && latestMs - ms <= GROUP_WINDOW_MS;
        })
      : explicitPairs;
  } else {
    // 2. Fallback: latest `side === 'after'` paired with a matching `side === 'before'` image.
    const afters = images.filter(item => item.side === 'after').sort(compareByTime);
    const befores = images.filter(item => item.side === 'before').sort(compareByTime);
    if (!afters.length || !befores.length) return [];

    const latestAfter = afters.at(-1);
    const afterTime = validTime(latestAfter.at) ? timeMs(latestAfter.at) : null;
    const sameCaption = befores.findLast(
      item => item.caption && latestAfter.caption && item.caption.trim().toLowerCase() === latestAfter.caption.trim().toLowerCase(),
    );
    const nearBefore = afterTime !== null
      ? befores.findLast(item => validTime(item.at) && Math.abs(afterTime - timeMs(item.at)) <= GROUP_WINDOW_MS)
      : null;
    const matchedBefore = sameCaption ?? nearBefore ?? befores.at(-1);
    if (matchedBefore) {
      candidatePairs = [{ id: `${matchedBefore.id}:${latestAfter.id}`, before: matchedBefore, after: latestAfter }];
    }
  }

  return candidatePairs
    .map(pair => ({
      ...pair,
      orientation: inferPairOrientation(pair),
      theme: inferPairTheme(pair),
      latestMs: pairLatestTimeMs(pair),
    }))
    .sort((a, b) => {
      const oDiff = orientationRank(a.orientation) - orientationRank(b.orientation);
      if (oDiff !== 0) return oDiff;
      const tDiff = themeRank(a.theme, activeTheme) - themeRank(b.theme, activeTheme);
      if (tDiff !== 0) return tDiff;
      if (a.latestMs !== b.latestMs) return b.latestMs - a.latestMs;
      return String(a.id).localeCompare(String(b.id));
    });
}

/**
 * Derive the latest visual aids (Proposed UX + As-built UX) from `thread.media`,
 * strictly excluding `evidence.html` and HTML verification reports.
 */
export function deriveVisualAids(thread, options = {}) {
  const rawMedia = Array.isArray(thread?.media) ? thread.media.filter(Boolean) : [];
  const usable = rawMedia.filter(item => !isExcludedVisualArtifact(item) && mediaTile(item) !== null);
  const mediaById = new Map(rawMedia.map(item => [item.id, item]));
  const activeTheme = options?.theme === 'dark' || options?.theme === 'light' ? options.theme : null;

  // Also capture media explicitly linked from comments classified as `proposed_ux`.
  const explicitProposedIds = new Set();
  for (const entry of flatConversation(thread)) {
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

  let pairAid = null;
  let pairBurstMs = -Infinity;
  const rawPairs = findLatestBeforeAfterPairs(usable, activeTheme);
  const resolvedPairs = rawPairs
    .map(pair => {
      const beforeTile = mediaTile(pair.before)?.image;
      const afterTile = mediaTile(pair.after)?.image;
      if (!beforeTile || !afterTile) return null;
      return {
        id: pair.id,
        caption: pair.after.caption.trim() || pair.before.caption.trim(),
        before: beforeTile,
        after: afterTile,
        at: pair.after.at ?? pair.before.at ?? null,
        orientation: pair.orientation,
        theme: pair.theme,
      };
    })
    .filter(Boolean);

  if (resolvedPairs.length > 0) {
    const primary = resolvedPairs[0];
    pairBurstMs = Math.max(...rawPairs.map(pair => pair.latestMs));
    pairAid = {
      mode: 'before_after',
      label: 'As-built UX',
      badge: 'Verified',
      caption: primary.caption,
      before: primary.before,
      after: primary.after,
      at: primary.at,
      pairs: resolvedPairs,
    };
  }

  let singleAsBuiltAid = null;
  const asBuiltCandidates = usable
    .filter(item => item.id !== latestProposed?.id && classifyMediaMilestone(item) === 'as_built_ux')
    .sort(compareByTime);
  const latestAsBuilt = asBuiltCandidates.at(-1) ?? null;
  if (latestAsBuilt) {
    singleAsBuiltAid = {
      mode: 'single',
      label: 'As-built UX',
      badge: latestAsBuilt.kind === 'video' ? 'Walkthrough' : 'Verified',
      caption: latestAsBuilt.caption.trim(),
      tile: mediaTile(latestAsBuilt).image,
      at: latestAsBuilt.at ?? null,
    };
  }

  let asBuilt = null;
  if (pairAid && singleAsBuiltAid) {
    const pairMs = Number.isFinite(pairBurstMs) ? pairBurstMs : (validTime(pairAid.at) ? timeMs(pairAid.at) : -Infinity);
    const singleMs = validTime(singleAsBuiltAid.at) ? timeMs(singleAsBuiltAid.at) : -Infinity;
    // Pick whichever is newer; prefer the before/after pair on tie or within the same upload burst.
    asBuilt = singleMs > pairMs + GROUP_WINDOW_MS ? singleAsBuiltAid : pairAid;
  } else {
    asBuilt = pairAid ?? singleAsBuiltAid;
  }

  // Fallback: if non-excluded visual media exists but neither proposed nor as-built matched,
  // surface the latest visual item as a single preview card.
  if (!proposed && !asBuilt && usable.length > 0) {
    const latest = [...usable].sort(compareByTime).at(-1);
    const tile = mediaTile(latest)?.image;
    if (tile) {
      asBuilt = {
        mode: 'single',
        label: 'Latest visual',
        badge: latest.kind === 'html' ? 'Interactive' : latest.kind === 'video' ? 'Video' : 'Preview',
        caption: latest.caption.trim(),
        tile,
        at: latest.at ?? null,
      };
    }
  }

  return {
    proposed,
    asBuilt,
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

  for (const item of usable) {
    const linkedChangeId = item.changeId
      || (typeof item.target === 'string' && item.target.startsWith('change:') ? item.target.slice('change:'.length) : null);
    if (linkedChangeId) {
      const bucket = explicitChangeMedia.get(linkedChangeId) ?? [];
      bucket.push(item);
      explicitChangeMedia.set(linkedChangeId, bucket);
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
      if (mediaLinkedToComment.has(item.id) || !validTime(item.at)) continue;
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
