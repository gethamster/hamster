// Pure milestone derivation for Hamster threads (Phase 1: zero backend/DB changes).
// Extracts high-signal milestones (Proposed UX, As-built UX, Built changes, Reviews,
// Decisions, and Pending questions/holds) from ThreadDetail with explicit
// `entry.data?.milestone` precedence and evidence-safe heuristic fallback.
import { timelineEvents } from './thread-timeline.mjs';
import { timelineIndex } from './timeline-placement.mjs';
import { GROUP_WINDOW_MS } from './media-card.mjs';
import { displayTitle } from './display-title.mjs';
import { markdownLinkLabels, splitFrontmatter } from './markdown.mjs';
import { knowledgeKind } from './knowledge-kind.mjs';
import { memberName } from './member-name.mjs';
import { shortDate } from './reader-dates.mjs';

const valid = at => typeof at === 'string' && Number.isFinite(Date.parse(at));
const time = at => Date.parse(at);

const EXPLICIT_MILESTONES = new Set(['proposed_ux', 'as_built_ux', 'review', 'decision']);

/**
 * Evidence / as-built exclusion regex — identifies verification artifacts like
 * `evidence.html`, benchmarks, or before/after HTML reports.
 */
export const AS_BUILT_EXCLUSION_RE = /\b(evidence|verification|benchmark|before[ /-]after|as[- ]built|walkthrough|test results?|regression|perf(ormance)?)\b/i;

const EVIDENCE_FILE_RE = /\bevidence(\.html)?\b/i;

/**
 * Tightened design-specific heuristic for Proposed UX media captions.
 * Intentionally excludes bare `\bproposal\b` and never classifies arbitrary HTML media.
 */
const PROPOSED_UX_RE = /\b(proposed\s+ux|ux\s+proposal|prototype|mockup|wireframe|design\s+concept|layout\s+proposal)\b/i;

/**
 * Heading/prefix heuristics for untagged comments without explicit `data.milestone`.
 * Prevents conversational prose mentioning "as-built", "after", "verified", or "prototype"
 * from being misclassified as UX milestones.
 */
const AS_BUILT_HEADING_RE = /^as[- ]built(?:\s+ux)?(?:\s*[:—–-]|\s|$)/i;
const PROPOSED_UX_HEADING_RE = /^(?:proposed\s+ux|ux\s+proposal|interactive\s+prototype|prototype|mockup|wireframe|design\s+concept|layout\s+proposal)(?:\s*[:—–-]|\s|$)/i;

/** Review verdict cues on comments. */
const REVIEW_CUE_RE = /\b(ready to merge|changes requested|review findings?|lgtm|looks good to merge|approved)\b/i;

const MEDIA_MARK = /\[media:([0-9a-f-]{36})\]/g;

export const MILESTONE_STAGE_LABELS = {
  proposed_ux: 'Proposed',
  as_built_ux: 'As-built',
  change: 'Built',
  review: 'Review',
  decision: 'Decision',
  question: 'Pending',
};

export const MILESTONE_BADGE_LABELS = {
  proposed_ux: 'Proposed UX',
  as_built_ux: 'As-built UX',
  change: 'Change',
  review: 'Review',
  decision: 'Decision',
  question: 'Pending',
};

/** Normalize an explicit `data.milestone` value, or null when absent/unrecognized. */
export function explicitMilestoneKind(value) {
  if (typeof value !== 'string') return null;
  const normalized = value.trim().toLowerCase();
  return EXPLICIT_MILESTONES.has(normalized) ? normalized : null;
}

/**
 * Exclude `evidence.html` and HTML verification/benchmark reports from visual aids,
 * milestone classification, and inline milestone artifact previews.
 */
export function isExcludedVisualArtifact(item) {
  if (!item || typeof item !== 'object') return true;
  const caption = typeof item.caption === 'string' ? item.caption.trim() : '';
  if (!caption) return true;
  if (EVIDENCE_FILE_RE.test(caption)) return true;
  if (item.kind === 'html' && AS_BUILT_EXCLUSION_RE.test(caption)) return true;
  return false;
}

/**
 * Classify a single media item as `'as_built_ux'`, `'proposed_ux'`, or `null`.
 * Excluded visual artifacts (`evidence.html` and HTML verification/benchmark reports)
 * are NEVER classified as `proposed_ux` or `as_built_ux`.
 */
export function classifyMediaMilestone(item) {
  if (!item || typeof item !== 'object') return null;
  const caption = typeof item.caption === 'string' ? item.caption.trim() : '';
  if (caption && isExcludedVisualArtifact(item)) {
    return null;
  }
  if (item.side === 'after' || item.source === 'walkthrough') {
    return 'as_built_ux';
  }
  if (caption && AS_BUILT_EXCLUSION_RE.test(caption)) {
    return 'as_built_ux';
  }
  if (caption && PROPOSED_UX_RE.test(caption)) {
    return 'proposed_ux';
  }
  return null;
}

/** First clean line of text, stripped of media markers and markdown heading prefixes. */
function cleanLine(text, fallback = 'Update') {
  const line = String(text ?? '')
    .replace(MEDIA_MARK, '')
    .replace(/\r\n/g, '\n')
    .split('\n')
    .map(part => part.trim())
    .find(Boolean);
  if (!line) return fallback;
  const stripped = line.replace(/^#{1,6}\s+/, '').replace(/^\*{1,2}(.+?)\*{1,2}$/, '$1').trim();
  return stripped.length > 96 ? `${stripped.slice(0, 93).trimEnd()}…` : stripped;
}

function joinMeta(...parts) {
  return parts.filter(Boolean).join(' · ');
}

function entryMediaIds(entry) {
  const fromData = Array.isArray(entry?.data?.mediaIds) ? entry.data.mediaIds : [];
  const fromBody = [...String(entry?.body ?? '').matchAll(MEDIA_MARK)].map(match => match[1]);
  return [...new Set([...fromData, ...fromBody])];
}

/** First non-empty line stripped of media markers, markdown heading markers, and prefix emphasis. */
function leadingHeadingText(text) {
  const line = String(text ?? '')
    .replace(MEDIA_MARK, '')
    .replace(/\r\n/g, '\n')
    .split('\n')
    .map(part => part.trim())
    .find(Boolean);
  if (!line) return '';
  return line
    .replace(/^#{1,6}\s+/, '')
    .replace(/^(\*\*|__|[*_])+/, '')
    .replace(/(\*\*|__|[*_])+(?=\s*[:—–-]|$)/g, '')
    .trim();
}

function classifyUntaggedMilestone(body, attached, about) {
  const text = String(body ?? '');
  const heading = leadingHeadingText(text);
  const mentionsEvidenceFile = EVIDENCE_FILE_RE.test(text);

  // 1. As-built UX: real non-excluded as_built_ux media, or an explicit heading/prefix
  //    (never a review/evidence-only note mentioning evidence.html).
  if (attached.some(item => classifyMediaMilestone(item) === 'as_built_ux')) {
    return 'as_built_ux';
  }
  if (heading && AS_BUILT_HEADING_RE.test(heading) && !mentionsEvidenceFile) {
    return 'as_built_ux';
  }

  // 2. Proposed UX: real non-excluded proposed_ux media, or an explicit design heading/prefix.
  if (attached.some(item => classifyMediaMilestone(item) === 'proposed_ux')) {
    return 'proposed_ux';
  }
  if (heading && PROPOSED_UX_HEADING_RE.test(heading) && !mentionsEvidenceFile && !AS_BUILT_EXCLUSION_RE.test(text)) {
    return 'proposed_ux';
  }

  // 3. Review comments on changes or carrying explicit review verdict cues.
  if (about?.kind === 'change') {
    return 'review';
  }
  if (REVIEW_CUE_RE.test(text)) {
    return 'review';
  }

  return null;
}

/**
 * Classify a conversation comment entry.
 * Explicit `entry.data?.milestone` always wins; otherwise evaluates non-excluded media
 * and heading-level UX prefixes before review cues.
 */
export function classifyCommentMilestone(entry, mediaById = new Map()) {
  if (!entry || entry.kind !== 'comment') return null;
  const explicit = explicitMilestoneKind(entry.data?.milestone);
  if (explicit) return explicit;

  const attached = entryMediaIds(entry).map(id => mediaById.get(id)).filter(Boolean);
  return classifyUntaggedMilestone(entry.body, attached, entry.about);
}

/** Flatten folded conversation entries in chronological order. */
function flatConversation(thread) {
  return (Array.isArray(thread?.conversation) ? thread.conversation : [])
    .flatMap(entry => entry?.kind === 'folded' ? (entry.entries ?? []) : [entry])
    .filter(Boolean);
}

function proposalTitle(proposal) {
  const title = splitFrontmatter(proposal?.file?.content ?? '').meta.find(([key]) => key === 'title')?.[1];
  return title || String(proposal?.file?.path ?? '').split('/').pop() || 'Decision';
}

const mediaActorKey = item => item?.byId ?? item?.by ?? null;

/**
 * Derive all high-signal milestones for a thread, ordered chronologically
 * (with undated open items at the end).
 */
export function threadMilestones(thread) {
  if (!thread || typeof thread !== 'object') return [];
  const mediaList = Array.isArray(thread.media) ? thread.media.filter(Boolean) : [];
  const mediaById = new Map(mediaList.map(item => [item.id, item]));
  const entries = flatConversation(thread);
  const milestones = [];
  const referencedMediaIds = new Set();

  // 1. Comment-derived milestones (explicit tag first, heuristic second).
  for (const entry of entries) {
    if (entry.kind !== 'comment' || !valid(entry.at)) continue;
    const ids = entryMediaIds(entry);
    for (const id of ids) referencedMediaIds.add(id);

    const kind = classifyCommentMilestone(entry, mediaById);
    if (!kind) continue;

    const firstMedia = ids.map(id => mediaById.get(id)).find(Boolean);
    const title = entry.body?.trim()
      ? cleanLine(entry.body, firstMedia?.caption || MILESTONE_BADGE_LABELS[kind])
      : cleanLine(firstMedia?.caption, MILESTONE_BADGE_LABELS[kind]);
    const author = entry.by?.name || null;
    const status = kind === 'proposed_ux' ? 'open' : 'done';

    milestones.push({
      key: `comment:${entry.entryId}`,
      kind,
      stageLabel: MILESTONE_STAGE_LABELS[kind],
      title,
      meta: joinMeta(author, shortDate(entry.at)),
      status,
      at: entry.at,
      target: { type: 'message', id: `entry:${entry.entryId}`, at: entry.at },
    });
  }

  // 2. Standalone media milestones (grouped by burst / walkthrough generation so heavy
  //    threads don't emit dozens of duplicate as_built_ux rows).
  const standaloneMedia = mediaList
    .filter(item => item.id && !referencedMediaIds.has(item.id) && valid(item.at))
    .sort((a, b) => time(a.at) - time(b.at));

  const mediaGroups = [];
  for (const item of standaloneMedia) {
    const kind = classifyMediaMilestone(item);
    if (!kind) continue;

    const isWalkthrough = item.source === 'walkthrough';
    const prev = mediaGroups.findLast(group =>
      group.kind === kind
      && (isWalkthrough
        ? group.walkthrough && group.generation === (item.generation ?? '')
        : !group.walkthrough
          && mediaActorKey(group) === mediaActorKey(item)
          && time(item.at) - time(group.items[0].at) <= GROUP_WINDOW_MS),
    );
    if (prev) {
      prev.items.push(item);
    } else {
      mediaGroups.push({
        kind,
        walkthrough: isWalkthrough,
        generation: item.generation ?? '',
        byId: item.byId ?? null,
        by: item.by ?? null,
        items: [item],
      });
    }
  }

  for (const group of mediaGroups) {
    const first = group.items[0];
    const newest = group.items.reduce((latest, item) => (time(item.at) > time(latest.at) ? item : latest), first);
    const cardKey = group.walkthrough ? `walkthrough:${group.generation}` : `media:${first.id}`;
    const countSuffix = group.items.length > 1 ? ` (+${group.items.length - 1})` : '';
    const title = group.walkthrough
      ? `Walkthrough: ${cleanLine(first.caption, 'Verification capture')}${countSuffix}`
      : `${cleanLine(first.caption, MILESTONE_BADGE_LABELS[group.kind])}${countSuffix}`;
    milestones.push({
      key: `media:${cardKey}`,
      kind: group.kind,
      stageLabel: MILESTONE_STAGE_LABELS[group.kind],
      title,
      meta: joinMeta(group.by, shortDate(newest.at)),
      status: group.kind === 'proposed_ux' ? 'open' : 'done',
      at: newest.at,
      target: { type: 'media', mediaId: first.id, cardKey, at: newest.at },
    });
  }

  // 3. Changes (standing changes from timelineEvents).
  const events = timelineEvents(thread);
  const changeEvents = events.filter(event => event.kind === 'change');
  const activeOrMergedChanges = changeEvents.filter(event => !['rejected', 'closed'].includes(event.state));
  const includedChanges = activeOrMergedChanges.length ? activeOrMergedChanges : changeEvents;

  for (const event of includedChanges) {
    const merged = event.state === 'merged';
    const status = merged ? 'done' : 'wait';
    const statusText = merged ? (event.actor ? `Merged by ${event.actor}` : 'Merged') : (event.status || 'Awaiting review');
    milestones.push({
      key: event.key,
      kind: 'change',
      stageLabel: MILESTONE_STAGE_LABELS.change,
      title: event.change || 'Change',
      meta: joinMeta(statusText, shortDate(event.at)),
      status,
      at: event.at,
      target: { type: 'change', id: event.id, href: event.href ?? null, at: event.at },
      ...(event.waitsForChecks && { waitsForChecks: true }),
    });
  }

  // 4. Decisions & knowledge proposals.
  const seenDecisionFiles = new Set();
  for (const artifact of thread.records?.artifacts ?? []) {
    if (!artifact) continue;
    const type = knowledgeKind(artifact.content, artifact.path);
    const proposal = artifact.fileId
      ? (thread.knowledgeProposals ?? []).find(item => item.fileId === artifact.fileId) ?? null
      : null;
    if (type !== 'decision' && !proposal) continue;
    if (artifact.fileId) seenDecisionFiles.add(artifact.fileId);

    const acceptedAt = artifact.acceptedAt ?? proposal?.acceptedAt ?? null;
    const acceptedBy = artifact.acceptedBy ?? proposal?.acceptedBy ?? null;
    const at = acceptedAt ?? artifact.publishedAt ?? artifact.at ?? proposal?.proposedAt ?? null;
    const title = displayTitle({ title: artifact.title, path: artifact.path }, 'Decision');
    milestones.push({
      key: `decision:${artifact.id}`,
      kind: 'decision',
      stageLabel: MILESTONE_STAGE_LABELS.decision,
      title,
      meta: joinMeta(acceptedAt ? (acceptedBy ? `Accepted by ${acceptedBy}` : 'Accepted') : 'Awaiting decision', shortDate(at)),
      status: acceptedAt ? 'done' : 'wait',
      at,
      target: { type: 'artifact', artifactId: artifact.id, at },
    });
  }

  for (const proposal of thread.knowledgeProposals ?? []) {
    if (!proposal || (proposal.fileId && seenDecisionFiles.has(proposal.fileId))) continue;
    const acceptedAt = proposal.acceptedAt ?? null;
    const at = acceptedAt ?? proposal.proposedAt ?? null;
    milestones.push({
      key: `proposal:${proposal.fileId}:${proposal.revision}`,
      kind: 'decision',
      stageLabel: MILESTONE_STAGE_LABELS.decision,
      title: proposalTitle(proposal),
      meta: joinMeta(acceptedAt ? (proposal.acceptedBy ? `Accepted by ${proposal.acceptedBy}` : 'Accepted') : 'Awaiting decision', shortDate(at)),
      status: acceptedAt ? 'done' : 'wait',
      at,
      target: { type: 'change', id: `proposal:${proposal.fileId}`, href: null, at },
    });
  }

  // 5. Pending questions, waiting help entries, and active holds.
  for (const question of thread.teamWork?.questions ?? []) {
    if (!question || question.answer != null) continue;
    const waitingFor = memberName(thread.members, question.respondentId, 'a teammate');
    milestones.push({
      key: `question:${question.id}`,
      kind: 'question',
      stageLabel: MILESTONE_STAGE_LABELS.question,
      title: cleanLine(markdownLinkLabels(question.question), 'Open question'),
      meta: `Asked of ${waitingFor}`,
      status: 'open',
      at: null,
      target: { type: 'question', key: `question:${question.id}` },
    });
  }

  for (const entry of entries) {
    if (entry.kind === 'comment' && entry.help?.state === 'waiting' && valid(entry.at)) {
      milestones.push({
        key: `help:${entry.entryId}`,
        kind: 'question',
        stageLabel: MILESTONE_STAGE_LABELS.question,
        title: cleanLine(entry.body, 'Help waiting on owner'),
        meta: joinMeta(entry.by?.name ? `From ${entry.by.name}` : 'Waiting on owner', shortDate(entry.at)),
        status: 'open',
        at: entry.at,
        target: { type: 'message', id: `entry:${entry.entryId}`, at: entry.at },
      });
    }
  }

  for (const hold of thread.holds ?? []) {
    if (!hold?.hold_id || hold.state !== 'in_force') continue;
    milestones.push({
      key: `hold:${hold.hold_id}`,
      kind: 'question',
      isHold: true,
      stageLabel: MILESTONE_STAGE_LABELS.question,
      title: `Hold on ${hold.holds ?? 'release'}`,
      meta: hold.holder?.name ? `Placed by ${hold.holder.name}` : 'Active hold',
      status: 'wait',
      at: hold.expires_at ?? null,
      target: { type: 'question', key: `hold:${hold.hold_id}` },
    });
  }

  const ordered = [
    ...milestones.filter(item => valid(item.at)).sort((a, b) => time(a.at) - time(b.at)),
    ...milestones.filter(item => !valid(item.at)),
  ];

  // Mark proposed_ux milestones as 'done' once superseded by a later proposed_ux,
  // any as_built_ux capture, or any merged change on the thread.
  const hasAsBuiltOrMergedChange = ordered.some(
    item => item.kind === 'as_built_ux' || (item.kind === 'change' && item.status === 'done'),
  );
  let lastProposedIndex = -1;
  for (let i = ordered.length - 1; i >= 0; i--) {
    if (ordered[i].kind === 'proposed_ux') {
      lastProposedIndex = i;
      break;
    }
  }
  if (hasAsBuiltOrMergedChange || lastProposedIndex > 0) {
    for (let i = 0; i < ordered.length; i++) {
      const item = ordered[i];
      if (item.kind === 'proposed_ux' && (hasAsBuiltOrMergedChange || i < lastProposedIndex)) {
        item.status = 'done';
      }
    }
  }

  return ordered;
}

/** What the button on a milestone's row says. */
export function milestoneActionLabel(item) {
  if (item.kind === 'change') return item.status === 'done' || item.waitsForChecks ? 'Open' : 'Review';
  if (item.status !== 'done' && item.kind === 'question' && !item.isHold) return 'Answer';
  return 'View';
}

/**
 * Pick at most `limit` (default 4) highest-signal milestones for the pinned
 * "Where things stand" card so blockers and key stages stay visible even on
 * 80+ event threads.
 * Returns `{ visible, overflow }`.
 */
export function summaryMilestones(milestones, limit = 4) {
  const list = Array.isArray(milestones) ? milestones : [];
  if (list.length <= limit) {
    return { visible: list, overflow: [] };
  }

  const chosenKeys = new Set();
  const pick = item => {
    if (!item || chosenKeys.has(item.key) || chosenKeys.size >= limit) return false;
    chosenKeys.add(item.key);
    return true;
  };

  // Always surface at least one open/waiting blocker first so pending items are never buried.
  const latestPending = list.findLast(item => item.kind === 'question' || item.status === 'open' || item.status === 'wait');
  const latestProposed = list.findLast(item => item.kind === 'proposed_ux');
  const latestAsBuilt = list.findLast(item => item.kind === 'as_built_ux');
  const latestChange = list.findLast(item => item.kind === 'change');
  const latestReview = list.findLast(item => item.kind === 'review');
  const latestDecision = list.findLast(item => item.kind === 'decision');

  pick(latestPending);
  pick(latestProposed);
  pick(latestChange ?? latestAsBuilt);
  pick(latestReview ?? latestDecision ?? latestAsBuilt);

  // Fill any remaining slots with the most recent unchosen milestones.
  for (let i = list.length - 1; i >= 0 && chosenKeys.size < limit; i--) {
    pick(list[i]);
  }

  const visible = list.filter(item => chosenKeys.has(item.key));
  const overflow = list.filter(item => !chosenKeys.has(item.key));
  return { visible, overflow };
}

/**
 * Determine the milestone badge for a rendered conversation message, if any.
 */
export function messageMilestone(message, thread) {
  if (!message) return null;
  const explicit = explicitMilestoneKind(message.milestone);
  if (explicit) {
    return {
      kind: explicit,
      label: MILESTONE_BADGE_LABELS[explicit],
      status: explicit === 'proposed_ux' ? 'open' : 'done',
    };
  }
  const mediaList = Array.isArray(thread?.media) ? thread.media : [];
  const mediaById = new Map(mediaList.map(item => [item?.id, item]));
  const ids = Array.isArray(message.mediaIds) ? message.mediaIds : [];
  const attached = ids.map(id => mediaById.get(id)).filter(Boolean);
  const kind = classifyUntaggedMilestone(message.text, attached, message.about);
  if (!kind) return null;
  return {
    kind,
    label: MILESTONE_BADGE_LABELS[kind],
    status: kind === 'proposed_ux' ? 'open' : 'done',
  };
}

/** Whether a timeline event is a high-signal key event (shown in "Key events" mode and accented on the Activity rail). */
export function isKeyTimelineEvent(event) {
  if (!event) return false;
  if (event.kind === 'change') return !['rejected', 'closed'].includes(event.state);
  if (event.kind === 'question') return true;
  if (event.kind === 'result') return true;
  if (event.kind === 'knowledge') return !event.system && !event.quiet;
  if (event.kind === 'conversation') {
    return ['decision', 'hold', 'outcome', 'change'].includes(event.entry);
  }
  return false;
}

/** Whether a standalone media card represents a key milestone (Proposed UX or As-built UX). */
export function isKeyMediaCard(card, mediaById = new Map()) {
  if (!card?.rows) return false;
  if (card.label === 'Walkthrough') return true;
  const tiles = card.rows.flat();
  return tiles.some(tile => {
    const raw = mediaById.get(tile.key);
    if (raw) return classifyMediaMilestone(raw) !== null;
    // Fallback when only tile metadata is present.
    const pseudo = {
      caption: tile.name,
      side: tile.name?.startsWith('After ·') ? 'after' : null,
      kind: tile.kind,
    };
    return classifyMediaMilestone(pseudo) !== null;
  });
}

/**
 * Resolve a milestone target to its `messageIndex` in `displayedMessages` so virtualized
 * timelines can jump directly to the right row.
 */
export function resolveMilestoneMessageIndex(target, displayedMessages) {
  const list = Array.isArray(displayedMessages) ? displayedMessages : [];
  if (!target || !list.length) return -1;

  if (target.type === 'message' && target.id) {
    const exact = list.findIndex(message => message?.id === target.id);
    if (exact >= 0) return exact;
  }

  if (target.type === 'media' && target.mediaId) {
    const byMedia = list.findIndex(message =>
      Array.isArray(message?.mediaIds) && message.mediaIds.includes(target.mediaId),
    );
    if (byMedia >= 0) return byMedia;
  }

  if (target.type === 'question' && !valid(target.at)) {
    return list.length - 1;
  }

  if (valid(target.at)) {
    const idx = timelineIndex(list, target.at);
    return Math.max(0, Math.min(list.length - 1, idx));
  }

  return list.length - 1;
}

/**
 * Build the unified Activity timeline for `Journey.tsx` (two-weight rail):
 * combines key milestones and routine timeline events, deduplicated and chronologically ordered.
 */
export function activityItems(thread) {
  if (!thread) return [];
  const milestones = threadMilestones(thread);
  const events = timelineEvents(thread);
  const milestoneKeys = new Set(milestones.map(item => item.key));
  const items = [];

  for (const milestone of milestones) {
    items.push({
      key: `ms:${milestone.key}`,
      at: milestone.at,
      title: `${milestone.stageLabel} → ${milestone.title}`,
      meta: milestone.meta,
      kind: milestone.kind,
      status: milestone.status,
      milestone: true,
      target: milestone.target,
    });
  }

  for (const event of events) {
    if (milestoneKeys.has(event.key)) continue;
    // Skip knowledge events already represented by a decision milestone.
    if (event.kind === 'knowledge' && event.artifactId && milestoneKeys.has(`decision:${event.artifactId}`)) continue;
    const title = event.kind === 'question'
      ? event.question
      : event.kind === 'change'
        ? `${event.text}: ${event.change}`
        : event.kind === 'knowledge'
          ? `${event.text}: ${event.change}`
          : event.text || 'Update';
    const meta = event.kind === 'change'
      ? joinMeta(event.status, shortDate(event.at))
      : joinMeta(event.detail, shortDate(event.at));
    items.push({
      key: `ev:${event.key}`,
      at: event.at,
      title,
      meta,
      kind: event.kind,
      status: null,
      milestone: isKeyTimelineEvent(event),
      target: event.artifactId
        ? { type: 'artifact', artifactId: event.artifactId, at: event.at }
        : event.kind === 'change'
          ? { type: 'change', id: event.id, href: event.href ?? null, at: event.at }
          : event.kind === 'question'
            ? { type: 'question', key: event.key, at: event.at }
            : { type: 'message', id: event.key, at: event.at },
    });
  }

  return [
    ...items.filter(item => valid(item.at)).sort((a, b) => time(a.at) - time(b.at)),
    ...items.filter(item => !valid(item.at)),
  ];
}
