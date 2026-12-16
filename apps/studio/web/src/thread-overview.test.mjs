import assert from 'node:assert/strict';
import test from 'node:test';
import {
  canSplitBeforeAfterPair,
  defaultBeforeAfterMode,
  deriveHumanComments,
  deriveMilestoneArtifacts,
  deriveThreadContext,
  deriveVisualAids,
  deriveWhereWereAt,
  isExcludedVisualArtifact,
  resolveBeforeAfterMode,
} from './thread-overview.mjs';
import { threadMilestones } from './thread-milestones.mjs';

const t = minutes => new Date(Date.parse('2026-12-10T10:00:00Z') + minutes * 60_000).toISOString();
const uuid = n => `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;

test('deriveThreadContext follows executionBrief -> human message (stripped) -> title precedence', () => {
  const projects = [{ id: 'proj-sys', name: 'System' }];

  const withBrief = deriveThreadContext({
    id: 'th-1',
    projectId: 'proj-sys',
    title: 'Thread title',
    executionBrief: 'Replace chronological feed with visual-first overview.',
    origin: { conversationId: 'chief-123', at: t(1), by: 'Max Tuzzolino' },
    messages: [
      { id: 'm1', author: 'Chief', text: 'Opened thread', at: t(2), assistant: true },
      { id: 'm2', author: 'Max Tuzzolino', text: `First human note [media:${uuid(1)}]`, at: t(5) },
    ],
    teamWork: { updatedAt: t(12) },
  }, projects);

  assert.equal(withBrief.summary, 'Replace chronological feed with visual-first overview.');
  assert.equal(withBrief.projectName, 'System');
  assert.equal(withBrief.starter, 'Max Tuzzolino');
  assert.equal(withBrief.originLabel, 'Originated in Chief');
  assert.equal(withBrief.updatedAt, t(12));

  const fromMessage = deriveThreadContext({
    id: 'th-2',
    project: 'Studio',
    title: 'Fallback title',
    members: [{ id: 'u1', name: 'Jordan', role: 'owner' }],
    messages: [
      { id: 'm1', author: 'System', text: 'System init', at: t(1), system: true },
      { id: 'm2', author: 'Jordan', text: `Clean summary without marker [media:${uuid(2)}]`, at: t(3) },
    ],
  });

  assert.equal(fromMessage.summary, 'Clean summary without marker');
  assert.equal(fromMessage.projectName, 'Studio');
  assert.equal(fromMessage.starter, 'Jordan');
  assert.equal(fromMessage.originLabel, null);
  assert.equal(fromMessage.updatedAt, t(3));

  const fromConversationComment = deriveThreadContext({
    id: 'th-2b',
    title: 'Thread title',
    messages: [{ id: 'm1', author: 'Chief', text: 'Chief only', at: t(1), assistant: true }],
    conversation: [
      { entryId: 'e-auto', kind: 'comment', at: t(2), by: { name: 'Delivery sandbox' }, body: 'Checkpoint', data: { agent: 'delivery' } },
      { entryId: 'e-human', kind: 'comment', at: t(3), by: { name: 'Edwin Chow' }, body: `Opening human context from conversation [media:${uuid(3)}]` },
    ],
  });
  assert.equal(fromConversationComment.summary, 'Opening human context from conversation');
  assert.equal(fromConversationComment.starter, 'Edwin Chow');

  // When only the title is available (or summary matches title normalized), summary is null to prevent duplicate H1.
  const fromTitle = deriveThreadContext({
    id: 'th-3',
    title: 'Only title available',
    messages: [{ id: 'm1', author: 'Chief', text: 'Chief only', at: t(1), assistant: true }],
  });
  assert.equal(fromTitle.summary, null);
  assert.equal(fromTitle.starter, null);

  const duplicateBrief = deriveThreadContext({
    id: 'th-4',
    title: 'Thread key events and milestones visibility',
    executionBrief: '  Thread key events   and milestones visibility. ',
    messages: [],
  });
  assert.equal(duplicateBrief.summary, null);
});

test('deriveWhereWereAt synthesizes crisp 1-sentence state across active, settled, working, and closed threads', () => {
  const activeThread = {
    teamWork: {
      attention: { stage: 'Review', state: 'Needs you', waitingFor: null },
      sourceChanges: [
        { id: 'c1', state: 'merged' },
        { id: 'c2', state: 'merged' },
        { id: 'c3', state: 'pending' },
      ],
    },
  };
  const activeMilestones = [
    { key: 'c1', kind: 'change', status: 'done' },
    { key: 'c2', kind: 'change', status: 'done' },
    { key: 'c3', kind: 'change', status: 'wait' },
    { key: 'q1', kind: 'question', status: 'open' },
  ];
  const active = deriveWhereWereAt(activeThread, activeMilestones);
  assert.equal(active.tone, 'wait');
  assert.equal(active.sentence, '1 change awaiting review and 1 open question; 2 changes merged and verified.');

  const settled = deriveWhereWereAt(
    {
      teamWork: {
        attention: { stage: 'Done', state: 'Done', waitingFor: null },
        sourceChanges: [
          { id: 'c1', state: 'merged' },
          { id: 'c2', state: 'merged' },
        ],
      },
    },
    [
      { key: 'c1', kind: 'change', status: 'done' },
      { key: 'c2', kind: 'change', status: 'done' },
    ],
  );
  assert.equal(settled.tone, 'done');
  assert.equal(settled.sentence, 'All 2 changes merged and verified — nothing remaining.');

  const working = deriveWhereWereAt(
    {
      teamWork: {
        attention: { stage: 'Running Studio web checks', state: 'Working', waitingFor: null },
        activity: { kind: 'active' },
        sourceChanges: [],
      },
    },
    [],
  );
  assert.equal(working.tone, 'working');
  assert.equal(working.sentence, 'Running Studio web checks.');

  const closed = deriveWhereWereAt(
    {
      teamWork: {
        attention: { stage: 'Closed', state: 'Done', status: { closed: { reason: 'finished' } }, waitingFor: null },
        sourceChanges: [{ id: 'c1', state: 'merged' }],
      },
    },
    [{ key: 'c1', kind: 'change', status: 'done' }],
  );
  assert.equal(closed.tone, 'done');
  assert.equal(closed.sentence, 'Thread closed — 1 change merged.');
});

test('deriveVisualAids excludes evidence.html / verification HTML and prefers paired before/after', () => {
  assert.equal(isExcludedVisualArtifact({ id: 'e1', kind: 'html', caption: 'evidence.html — light & dark' }), true);
  assert.equal(isExcludedVisualArtifact({ id: 'e2', kind: 'html', caption: 'Verification report for timeline' }), true);
  assert.equal(isExcludedVisualArtifact({ id: 'p1', kind: 'html', caption: 'Interactive prototype: Thread overview v2' }), false);
  assert.equal(isExcludedVisualArtifact({ id: 'a1', kind: 'image', side: 'after', caption: 'As-built overview' }), false);

  const aids = deriveVisualAids({
    media: [
      { id: 'ev-1', kind: 'html', caption: 'evidence.html — verification report', at: t(50) },
      { id: 'ev-2', kind: 'html', caption: 'Benchmark: performance results', at: t(51) },
      { id: 'proto-old', kind: 'html', caption: 'Wireframe: old layout', at: t(2) },
      { id: 'proto-new', kind: 'html', caption: 'Interactive prototype: Visual overview v2', at: t(10) },
      { id: 'shot-before', kind: 'image', side: 'before', pair: 'p-header', caption: 'Thread overview', at: t(20), width: 1200, height: 800 },
      { id: 'shot-after', kind: 'image', side: 'after', pair: 'p-header', caption: 'Thread overview', at: t(21), width: 1200, height: 800 },
    ],
  });

  assert.equal(aids.totalMediaCount, 4);
  assert.equal(aids.proposed?.mode, 'single');
  assert.equal(aids.proposed?.tile.key, 'proto-new');
  assert.equal(aids.proposed?.badge, 'Prototype');
  assert.equal(aids.asBuilt?.mode, 'before_after');
  assert.equal(aids.asBuilt?.before.key, 'shot-before');
  assert.equal(aids.asBuilt?.after.key, 'shot-after');

  // Fallback: non-excluded generic visual media surfaces as single preview card when neither proposed nor as-built matches.
  const fallback = deriveVisualAids({
    media: [
      { id: 'ev-only', kind: 'html', caption: 'evidence.html', at: t(1) },
      { id: 'img-1', kind: 'image', caption: 'Dashboard screenshot', at: t(5) },
    ],
  });
  assert.equal(fallback.proposed, null);
  assert.equal(fallback.asBuilt?.mode, 'single');
  assert.equal(fallback.asBuilt?.tile.key, 'img-1');
  assert.equal(fallback.asBuilt?.label, 'Latest visual');

  // Newer standalone as_built_ux capture beats a stale before_after pair.
  const newerAsBuilt = deriveVisualAids({
    media: [
      { id: 'old-before', kind: 'image', side: 'before', pair: 'old-pair', caption: 'Old composer', at: t(5), width: 1200, height: 800 },
      { id: 'old-after', kind: 'image', side: 'after', pair: 'old-pair', caption: 'Old composer', at: t(6), width: 1200, height: 800 },
      { id: 'new-asbuilt', kind: 'image', side: 'after', caption: 'As-built ThreadOverview v3 light 1440px', at: t(30), width: 1440, height: 900 },
    ],
  });
  assert.equal(newerAsBuilt.asBuilt?.mode, 'single');
  assert.equal(newerAsBuilt.asBuilt?.tile.key, 'new-asbuilt');

  // Same-burst standalone as_built_ux still prefers the before_after pair.
  const sameBurst = deriveVisualAids({
    media: [
      { id: 'b1', kind: 'image', side: 'before', pair: 'p1', caption: 'Overview', at: t(20), width: 1200, height: 800 },
      { id: 'a1', kind: 'image', side: 'after', pair: 'p1', caption: 'Overview', at: t(21), width: 1200, height: 800 },
      { id: 'extra-after', kind: 'image', side: 'after', caption: 'Overview dark', at: t(21.5), width: 1200, height: 800 },
    ],
  });
  assert.equal(sameBurst.asBuilt?.mode, 'before_after');
  assert.equal(sameBurst.asBuilt?.after.key, 'a1');
  assert.equal(sameBurst.asBuilt?.pairs.length, 1);
});

test('deriveVisualAids prioritizes landscape desktop pairs over later portrait phone pairs and matches active theme', () => {
  const media = [
    // Stale older burst (should be excluded from latest burst pairs)
    { id: 'old-b', kind: 'image', side: 'before', pair: 'stale-desktop', caption: 'Old desktop light', at: t(1), width: 1440, height: 900 },
    { id: 'old-a', kind: 'image', side: 'after', pair: 'stale-desktop', caption: 'Old desktop light', at: t(2), width: 1440, height: 900 },
    // Latest burst: desktop uploaded first, portrait phone uploaded LAST
    { id: 'dl-b', kind: 'image', side: 'before', pair: 'desktop-light', caption: 'Overview desktop light', at: t(20), width: 1440, height: 900 },
    { id: 'dl-a', kind: 'image', side: 'after', pair: 'desktop-light', caption: 'Overview desktop light', at: t(20.1), width: 1440, height: 900 },
    { id: 'dd-b', kind: 'image', side: 'before', pair: 'desktop-dark', caption: 'Overview desktop dark', at: t(20.2), width: 1440, height: 900 },
    { id: 'dd-a', kind: 'image', side: 'after', pair: 'desktop-dark', caption: 'Overview desktop dark', at: t(20.3), width: 1440, height: 900 },
    { id: 'ml-b', kind: 'image', side: 'before', pair: 'mobile-light', caption: 'Overview mobile light', at: t(20.4), width: 390, height: 844 },
    { id: 'ml-a', kind: 'image', side: 'after', pair: 'mobile-light', caption: 'Overview mobile light', at: t(20.5), width: 390, height: 844 },
    { id: 'md-b', kind: 'image', side: 'before', pair: 'mobile-dark', caption: 'Overview mobile dark', at: t(20.6), width: 390, height: 844 },
    { id: 'md-a', kind: 'image', side: 'after', pair: 'mobile-dark', caption: 'Overview mobile dark', at: t(20.7), width: 390, height: 844 },
  ];

  // Light theme: desktop-light is index 0, desktop-dark is index 1, then portrait pairs.
  const lightAids = deriveVisualAids({ media }, { theme: 'light' });
  assert.equal(lightAids.asBuilt?.mode, 'before_after');
  assert.deepEqual(
    lightAids.asBuilt?.pairs.map(p => p.id),
    ['desktop-light', 'desktop-dark', 'mobile-light', 'mobile-dark'],
  );
  assert.equal(lightAids.asBuilt?.after.key, 'dl-a');
  assert.equal(lightAids.asBuilt?.pairs[0].orientation, 'landscape');
  assert.equal(lightAids.asBuilt?.pairs[2].orientation, 'portrait');

  // Dark theme: desktop-dark is index 0, desktop-light is index 1, then mobile-dark, mobile-light.
  const darkAids = deriveVisualAids({ media }, { theme: 'dark' });
  assert.equal(darkAids.asBuilt?.mode, 'before_after');
  assert.deepEqual(
    darkAids.asBuilt?.pairs.map(p => p.id),
    ['desktop-dark', 'desktop-light', 'mobile-dark', 'mobile-light'],
  );
  assert.equal(darkAids.asBuilt?.after.key, 'dd-a');
  assert.equal(darkAids.asBuilt?.pairs[0].theme, 'dark');

  // Reversing upload order produces the exact same deterministic ordering.
  const reversedAids = deriveVisualAids({ media: [...media].reverse() }, { theme: 'light' });
  assert.deepEqual(
    reversedAids.asBuilt?.pairs.map(p => p.id),
    ['desktop-light', 'desktop-dark', 'mobile-light', 'mobile-dark'],
  );
});

test('deriveMilestoneArtifacts links comment, paired media, walkthrough, and change media while excluding evidence.html', () => {
  const protoId = uuid(10);
  const beforeId = uuid(11);
  const afterId = uuid(12);
  const evidenceId = uuid(13);
  const reviewShotId = uuid(14);

  const thread = {
    id: 'th-art',
    projectId: 'proj-1',
    title: 'Visual overview thread',
    media: [
      { id: protoId, kind: 'html', caption: 'Interactive prototype: v2 layout', by: 'Max', byId: 'u1', at: t(5) },
      { id: beforeId, kind: 'image', side: 'before', pair: 'pair-1', caption: 'Overview light', by: 'Sam', byId: 'u2', at: t(20) },
      { id: afterId, kind: 'image', side: 'after', pair: 'pair-1', caption: 'Overview light', by: 'Sam', byId: 'u2', at: t(21) },
      { id: evidenceId, kind: 'html', caption: 'evidence.html — verification report', by: 'Sam', byId: 'u2', at: t(22) },
      { id: reviewShotId, kind: 'image', caption: 'Dark mode contrast check', by: 'Max', byId: 'u1', at: t(30) },
    ],
    conversation: [
      {
        entryId: 'e-proto',
        kind: 'comment',
        at: t(5),
        by: { memberId: 'u1', name: 'Max' },
        body: `Sharing prototype [media:${protoId}]`,
        data: { milestone: 'proposed_ux', mediaIds: [protoId] },
      },
      {
        entryId: 'e-review',
        kind: 'comment',
        at: t(30),
        by: { memberId: 'u1', name: 'Max' },
        about: { kind: 'change', id: 'chg-1', title: 'Wire visual overview' },
        body: `Looks great, verified dark mode [media:${reviewShotId}]`,
        data: { mediaIds: [reviewShotId, evidenceId] },
      },
    ],
    teamWork: {
      sourceChanges: [
        { id: 'chg-1', title: 'Wire visual overview', state: 'pending', raisedAt: t(19), updatedAt: t(25) },
      ],
      questions: [],
    },
    members: [
      { id: 'u1', name: 'Max', role: 'owner' },
      { id: 'u2', name: 'Sam', role: 'member' },
    ],
    records: { artifacts: [] },
    knowledgeProposals: [],
  };

  const milestones = threadMilestones(thread);
  const artifacts = deriveMilestoneArtifacts(thread, milestones);

  // Comment milestone carries its prototype HTML tile.
  assert.deepEqual(artifacts['comment:e-proto']?.map(tile => tile.key), [protoId]);

  // Review milestone carries its screenshot and excludes evidence.html.
  assert.deepEqual(artifacts['comment:e-review']?.map(tile => tile.key), [reviewShotId]);

  // Change milestone carries explicit review screenshot AND the paired before/after from its window, never evidence.html.
  const changeKey = milestones.find(m => m.kind === 'change')?.key;
  assert.ok(changeKey);
  const changeTiles = artifacts[changeKey]?.map(tile => tile.key) ?? [];
  assert.ok(changeTiles.includes(reviewShotId), 'includes explicit change-comment screenshot');
  assert.ok(changeTiles.includes(beforeId), 'includes paired before shot');
  assert.ok(changeTiles.includes(afterId), 'includes paired after shot');
  assert.ok(!changeTiles.includes(evidenceId), 'excludes evidence.html');
});

test('deriveHumanComments surfaces real human comments and filters out automated/sandbox entries and verbatim opening brief', () => {
  const shotId = uuid(20);
  const evId = uuid(21);
  const thread = {
    id: 'th-comments',
    projectId: 'proj-1',
    viewerId: 'u1',
    title: 'Thread overview v2',
    executionBrief: 'Replace chronological feed with inline visual overview.',
    media: [
      { id: shotId, kind: 'image', caption: 'Header mockup', at: t(15) },
      { id: evId, kind: 'html', caption: 'evidence.html', at: t(16) },
    ],
    messages: [
      { id: 'm-open', authorId: 'u1', author: 'Max', text: 'Replace chronological feed with inline visual overview.', at: t(1) },
      { id: 'm-chief', authorId: 'chief', author: 'Chief', text: 'Starting delivery sandbox.', at: t(2), assistant: true },
      { id: 'm-human', authorId: 'u2', author: 'Jordan', text: 'Let us keep the composer pinned at the bottom.', at: t(10) },
    ],
    conversation: [
      {
        entryId: 'e-sandbox',
        kind: 'comment',
        at: t(12),
        by: { memberId: 'u2', name: 'Jordan' },
        body: 'Synced branch checkpoint #1',
        data: { agent: 'delivery-sandbox' },
      },
      {
        entryId: 'e-max',
        kind: 'comment',
        at: t(15),
        by: { memberId: 'u1', name: 'Max' },
        about: { kind: 'change', id: 'chg-1', title: 'Add ThreadOverview' },
        body: `Much nicer! Comments are important to champion too. [media:${shotId}]`,
        data: { mediaIds: [shotId, evId] },
      },
    ],
  };

  const comments = deriveHumanComments(thread);
  assert.equal(comments.length, 2);
  assert.equal(comments[0].author, 'Jordan');
  assert.equal(comments[0].text, 'Let us keep the composer pinned at the bottom.');
  assert.equal(comments[0].outgoing, false);

  assert.equal(comments[1].author, 'Max');
  assert.equal(comments[1].text, 'Much nicer! Comments are important to champion too.');
  assert.equal(comments[1].outgoing, true);
  assert.equal(comments[1].about?.kind, 'change');
  assert.deepEqual(comments[1].tiles.map(tile => tile.key), [shotId]);
});

test('change milestones in Remaining and Done carry direct #releases change hrefs with and without visual artifacts', () => {
  const shotId = uuid(30);
  const thread = {
    id: 'th-change-links',
    projectId: 'proj-sys',
    title: 'Direct change row links',
    media: [
      { id: shotId, kind: 'image', caption: 'After layout check', side: 'after', at: t(20) },
    ],
    conversation: [
      {
        entryId: 'e-chg-with-art',
        kind: 'comment',
        at: t(20),
        by: { memberId: 'u1', name: 'Max' },
        about: { kind: 'change', id: 'chg-with-art', title: 'Change with visual' },
        body: `Verified visual [media:${shotId}]`,
        data: { mediaIds: [shotId] },
      },
    ],
    teamWork: {
      sourceChanges: [
        { id: 'chg-done', title: 'Merged change without visuals', state: 'merged', raisedAt: t(1), approvedAt: t(2) },
        { id: 'chg-plain', title: 'Pending change without visuals', state: 'pending', raisedAt: t(3), updatedAt: t(3) },
        { id: 'chg-with-art', title: 'Pending change with visuals', state: 'pending', raisedAt: t(19), updatedAt: t(20) },
      ],
      questions: [],
    },
    members: [{ id: 'u1', name: 'Max', role: 'owner' }],
    records: { artifacts: [] },
    knowledgeProposals: [],
  };

  const milestones = threadMilestones(thread);
  const artifacts = deriveMilestoneArtifacts(thread, milestones);

  const doneChange = milestones.find(m => m.key === 'change:chg-done');
  const plainPending = milestones.find(m => m.key === 'change:chg-plain');
  const visualPending = milestones.find(m => m.key === 'change:chg-with-art');

  assert.equal(doneChange?.status, 'done');
  assert.equal(doneChange?.target.type, 'change');
  assert.equal(doneChange?.target.href, '#releases?project=proj-sys&change=chg-done');
  assert.equal((artifacts[doneChange.key] ?? []).length, 0);

  assert.equal(plainPending?.status, 'wait');
  assert.equal(plainPending?.target.type, 'change');
  assert.equal(plainPending?.target.href, '#releases?project=proj-sys&change=chg-plain');
  assert.equal((artifacts[plainPending.key] ?? []).length, 0);

  assert.equal(visualPending?.status, 'wait');
  assert.equal(visualPending?.target.type, 'change');
  assert.equal(visualPending?.target.href, '#releases?project=proj-sys&change=chg-with-art');
  assert.deepEqual(artifacts[visualPending.key]?.map(tile => tile.key), [shotId]);
});

test('deriveMilestoneArtifacts groups standalone media bursts consistently when byId is undefined', () => {
  const s1 = uuid(41);
  const s2 = uuid(42);
  const s3 = uuid(43);
  const thread = {
    id: 'th-art-burst',
    projectId: 'proj-sys',
    title: 'Burst artifact matching',
    media: [
      { id: s1, kind: 'image', side: 'after', caption: 'As-built light', by: 'Edwin Chow', at: t(10) },
      { id: s2, kind: 'image', side: 'after', caption: 'As-built dark', by: 'Edwin Chow', at: t(10.5) },
      { id: s3, kind: 'image', side: 'after', caption: 'Other author shot', by: 'Jordan Lee', at: t(10.6) },
    ],
    conversation: [],
    teamWork: { sourceChanges: [], questions: [] },
    records: { artifacts: [] },
    knowledgeProposals: [],
    members: [],
  };

  const milestones = threadMilestones(thread);
  const artifacts = deriveMilestoneArtifacts(thread, milestones);
  assert.equal(milestones.length, 2);
  assert.deepEqual(artifacts[milestones[0].key]?.map(tile => tile.key), [s1, s2]);
  assert.deepEqual(artifacts[milestones[1].key]?.map(tile => tile.key), [s3]);
});

test('canSplitBeforeAfterPair gates split mode on matching positive aspect ratios (<= 1.25x delta)', () => {
  // Exact match (landscape and portrait)
  assert.equal(canSplitBeforeAfterPair({ width: 1440, height: 900 }, { width: 1440, height: 900 }), true);
  assert.equal(canSplitBeforeAfterPair({ width: 390, height: 844 }, { width: 390, height: 844 }), true);

  // Within 1.25x tolerance (1.6 vs 2.0 -> ratio 1.25 exact)
  assert.equal(canSplitBeforeAfterPair({ width: 1600, height: 1000 }, { width: 2000, height: 1000 }), true);
  assert.equal(canSplitBeforeAfterPair({ width: 2000, height: 1000 }, { width: 1600, height: 1000 }), true);

  // Exceeds 1.25x tolerance (portrait vs wide landscape, or 1.6 vs 2.1 -> 1.3125x)
  assert.equal(canSplitBeforeAfterPair({ width: 390, height: 844 }, { width: 1440, height: 500 }), false);
  assert.equal(canSplitBeforeAfterPair({ width: 1600, height: 1000 }, { width: 2100, height: 1000 }), false);

  // Missing or invalid dimensions cannot split until loaded dimensions are known
  assert.equal(canSplitBeforeAfterPair(null, { width: 1440, height: 900 }), false);
  assert.equal(canSplitBeforeAfterPair({ width: 1440, height: 900 }, undefined), false);
  assert.equal(canSplitBeforeAfterPair({ width: 0, height: 900 }, { width: 1440, height: 900 }), false);
  assert.equal(canSplitBeforeAfterPair({ width: 1440, height: -10 }, { width: 1440, height: 900 }), false);
});

test('defaultBeforeAfterMode picks stacked for wide horizontal pairs and side-by-side otherwise', () => {
  // Both wide (>= 1.8) -> stacked
  assert.equal(defaultBeforeAfterMode({ width: 1800, height: 1000 }, { width: 1800, height: 1000 }), 'stacked');
  assert.equal(defaultBeforeAfterMode({ width: 1400, height: 500 }, { width: 1400, height: 520 }), 'stacked');

  // One very wide (>= 2.0) and both landscape -> stacked
  assert.equal(defaultBeforeAfterMode({ width: 1600, height: 1000 }, { width: 2200, height: 1000 }), 'stacked');

  // Standard 16:10 and 16:9 -> side-by-side
  assert.equal(defaultBeforeAfterMode({ width: 1440, height: 900 }, { width: 1440, height: 900 }), 'side-by-side');
  assert.equal(defaultBeforeAfterMode({ width: 1600, height: 900 }, { width: 1600, height: 900 }), 'side-by-side');

  // Portrait pair and mismatched portrait + wide landscape -> side-by-side
  assert.equal(defaultBeforeAfterMode({ width: 390, height: 844 }, { width: 390, height: 844 }), 'side-by-side');
  assert.equal(defaultBeforeAfterMode({ width: 390, height: 844 }, { width: 1400, height: 420 }), 'side-by-side');

  // Missing dimensions -> side-by-side
  assert.equal(defaultBeforeAfterMode(undefined, undefined), 'side-by-side');
});

test('resolveBeforeAfterMode falls back from split when the active pair is not split-compatible', () => {
  // Switching from split to a mismatched portrait + landscape pair falls back to side-by-side
  assert.equal(
    resolveBeforeAfterMode('split', { width: 390, height: 844 }, { width: 1400, height: 420 }),
    'side-by-side',
  );

  // Switching from split to a wide landscape pair with >1.25x ratio delta falls back to stacked
  assert.equal(
    resolveBeforeAfterMode('split', { width: 1500, height: 1000 }, { width: 2400, height: 800 }),
    'stacked',
  );

  // Compatible pair preserves split
  assert.equal(
    resolveBeforeAfterMode('split', { width: 1440, height: 900 }, { width: 1440, height: 900 }),
    'split',
  );

  // Non-split modes are always allowed
  assert.equal(
    resolveBeforeAfterMode('stacked', { width: 390, height: 844 }, { width: 1400, height: 420 }),
    'stacked',
  );
  assert.equal(
    resolveBeforeAfterMode('side-by-side', { width: 1400, height: 420 }, { width: 1400, height: 420 }),
    'side-by-side',
  );
});
