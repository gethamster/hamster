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

test('deriveWhereWereAt names the checks that stop a change instead of asking for a review', () => {
  const message = 'Checks failed: ci. The change can merge after all checks pass.';
  const failed = { id: 'github:9:7', state: 'pending', checksWait: { state: 'failed', label: 'Checks failed', detail: 'ci', message, canApprove: true } };
  const thread = { teamWork: { attention: { state: 'Working', stage: 'Checks failed', waitingFor: { kind: 'change_checks', message } }, sourceChanges: [failed] } };
  assert.deepEqual(deriveWhereWereAt(thread, []), { tone: 'wait', sentence: message });
  const mixed = { teamWork: { attention: { state: 'Needs you', waitingFor: { kind: 'change_review' } }, sourceChanges: [failed, { id: 'submission:1', state: 'pending' }] } };
  assert.equal(deriveWhereWereAt(mixed, []).sentence, '1 change awaiting review and 1 change waiting for checks to pass.');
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
  assert.equal(closed.sentence, 'Thread finished — 1 change merged.');
  for (const reason of ['replaced', 'dropped']) {
    const other = deriveWhereWereAt({ teamWork: { attention: { status: { closed: { reason } } }, sourceChanges: [] } }, []);
    assert.deepEqual([other.tone, other.sentence], ['ended', `Thread ${reason}.`]);
  }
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
  assert.equal(aids.asBuilt?.mode, 'gallery');
  assert.equal(aids.asBuilt?.scenarios.length, 1);
  assert.equal(aids.asBuilt?.scenarios[0].kind, 'before_after');
  assert.equal(aids.asBuilt?.scenarios[0].before?.key, 'shot-before');
  assert.equal(aids.asBuilt?.scenarios[0].after?.key, 'shot-after');

  // Fallback: non-excluded generic visual media surfaces in gallery when neither proposed nor change matches.
  const fallback = deriveVisualAids({
    media: [
      { id: 'ev-only', kind: 'html', caption: 'evidence.html', at: t(1) },
      { id: 'img-1', kind: 'image', caption: 'Dashboard screenshot', at: t(5) },
    ],
  });
  assert.equal(fallback.proposed, null);
  assert.equal(fallback.asBuilt?.mode, 'gallery');
  assert.equal(fallback.asBuilt?.scenarios.length, 1);
  assert.equal(fallback.asBuilt?.scenarios[0].kind, 'single');
  assert.equal(fallback.asBuilt?.scenarios[0].tile?.key, 'img-1');
  assert.equal(fallback.asBuilt?.label, 'As-built UX');

  // Newer standalone capture (>15m later) becomes latest pass and records earlier captures.
  const newerAsBuilt = deriveVisualAids({
    media: [
      { id: 'old-before', kind: 'image', side: 'before', pair: 'old-pair', caption: 'Old composer', at: t(5), width: 1200, height: 800 },
      { id: 'old-after', kind: 'image', side: 'after', pair: 'old-pair', caption: 'Old composer', at: t(6), width: 1200, height: 800 },
      { id: 'new-asbuilt', kind: 'image', side: 'after', caption: 'As-built ThreadOverview v3 light 1440px', at: t(30), width: 1440, height: 900 },
    ],
  });
  assert.equal(newerAsBuilt.asBuilt?.mode, 'gallery');
  assert.equal(newerAsBuilt.asBuilt?.scenarios.length, 1);
  assert.equal(newerAsBuilt.asBuilt?.scenarios[0].kind, 'single');
  assert.equal(newerAsBuilt.asBuilt?.scenarios[0].tile?.key, 'new-asbuilt');
  assert.equal(newerAsBuilt.asBuilt?.earlierMediaCount, 2);

  // Same-pass standalone image is preserved alongside the before_after pair (never dropped!).
  const sameBurst = deriveVisualAids({
    media: [
      { id: 'b1', kind: 'image', side: 'before', pair: 'p1', caption: 'Overview', at: t(20), width: 1200, height: 800 },
      { id: 'a1', kind: 'image', side: 'after', pair: 'p1', caption: 'Overview', at: t(21), width: 1200, height: 800 },
      { id: 'extra-after', kind: 'image', side: 'after', caption: 'Overview dark', at: t(21.5), width: 1200, height: 800 },
    ],
  });
  assert.equal(sameBurst.asBuilt?.mode, 'gallery');
  assert.equal(sameBurst.asBuilt?.scenarios.length, 2);
  assert.equal(sameBurst.asBuilt?.scenarios[0].kind, 'before_after');
  assert.equal(sameBurst.asBuilt?.scenarios[0].after?.key, 'a1');
  assert.equal(sameBurst.asBuilt?.scenarios[1].kind, 'single');
  assert.equal(sameBurst.asBuilt?.scenarios[1].tile?.key, 'extra-after');
});

test('deriveVisualAids prioritizes landscape desktop pairs over portrait phone pairs and collapses Light/Dark variants', () => {
  const media = [
    // Stale older pass (>15m earlier, goes to earlierMediaCount)
    { id: 'old-b', kind: 'image', side: 'before', pair: 'stale-desktop', caption: 'Old desktop light', at: t(1), width: 1440, height: 900 },
    { id: 'old-a', kind: 'image', side: 'after', pair: 'stale-desktop', caption: 'Old desktop light', at: t(2), width: 1440, height: 900 },
    // Latest pass: desktop light/dark + mobile light/dark
    { id: 'dl-b', kind: 'image', side: 'before', pair: 'desktop-light', caption: 'Overview desktop light', at: t(20), width: 1440, height: 900 },
    { id: 'dl-a', kind: 'image', side: 'after', pair: 'desktop-light', caption: 'Overview desktop light', at: t(20.1), width: 1440, height: 900 },
    { id: 'dd-b', kind: 'image', side: 'before', pair: 'desktop-dark', caption: 'Overview desktop dark', at: t(20.2), width: 1440, height: 900 },
    { id: 'dd-a', kind: 'image', side: 'after', pair: 'desktop-dark', caption: 'Overview desktop dark', at: t(20.3), width: 1440, height: 900 },
    { id: 'ml-b', kind: 'image', side: 'before', pair: 'mobile-light', caption: 'Overview mobile light', at: t(20.4), width: 390, height: 844 },
    { id: 'ml-a', kind: 'image', side: 'after', pair: 'mobile-light', caption: 'Overview mobile light', at: t(20.5), width: 390, height: 844 },
    { id: 'md-b', kind: 'image', side: 'before', pair: 'mobile-dark', caption: 'Overview mobile dark', at: t(20.6), width: 390, height: 844 },
    { id: 'md-a', kind: 'image', side: 'after', pair: 'mobile-dark', caption: 'Overview mobile dark', at: t(20.7), width: 390, height: 844 },
  ];

  // Light theme: 2 collapsed scenarios (desktop first, mobile second), defaulting to light variant.
  const lightAids = deriveVisualAids({ media }, { theme: 'light' });
  assert.equal(lightAids.asBuilt?.mode, 'gallery');
  assert.equal(lightAids.asBuilt?.earlierMediaCount, 2);
  assert.equal(lightAids.asBuilt?.scenarios.length, 2);
  assert.equal(lightAids.asBuilt?.scenarios[0].viewport, 'desktop');
  assert.equal(lightAids.asBuilt?.scenarios[0].orientation, 'landscape');
  assert.equal(lightAids.asBuilt?.scenarios[0].after?.key, 'dl-a');
  assert.equal(lightAids.asBuilt?.scenarios[0].variants?.light?.id, 'desktop-light');
  assert.equal(lightAids.asBuilt?.scenarios[0].variants?.dark?.id, 'desktop-dark');
  assert.equal(lightAids.asBuilt?.scenarios[1].viewport, 'mobile');
  assert.equal(lightAids.asBuilt?.scenarios[1].orientation, 'portrait');
  assert.equal(lightAids.asBuilt?.scenarios[1].variants?.light?.id, 'mobile-light');
  assert.equal(lightAids.asBuilt?.scenarios[1].variants?.dark?.id, 'mobile-dark');

  // Dark theme: same 2 scenarios, defaulting to dark variant.
  const darkAids = deriveVisualAids({ media }, { theme: 'dark' });
  assert.equal(darkAids.asBuilt?.scenarios.length, 2);
  assert.equal(darkAids.asBuilt?.scenarios[0].after?.key, 'dd-a');
  assert.equal(darkAids.asBuilt?.scenarios[1].after?.key, 'md-a');

  // Reversing upload order produces the exact same deterministic ordering.
  const reversedAids = deriveVisualAids({ media: [...media].reverse() }, { theme: 'light' });
  assert.deepEqual(
    reversedAids.asBuilt?.scenarios.map(s => s.id),
    lightAids.asBuilt?.scenarios.map(s => s.id),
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

test('deriveVisualAids change precedence: active pending change wins over merged, and merged fallback flags newer empty active change', () => {
  const mMerged = uuid(101);
  const mPending = uuid(102);

  // Active pending change with media wins over merged change.
  const withPendingMedia = deriveVisualAids({
    teamWork: {
      sourceChanges: [
        { id: 'chg-merged', state: 'merged', sourceBranch: 'feat/old', title: 'Old merged', raisedAt: t(5), approvedAt: t(10), headSha: 'aaa1111' },
        { id: 'chg-pending', state: 'pending', sourceBranch: 'chowed/new-gallery', title: 'New gallery', raisedAt: t(20), updatedAt: t(25), headSha: 'bbb2222' },
      ],
    },
    media: [
      { id: mMerged, kind: 'image', caption: 'Merged shot', at: t(8), changes: [{ changeId: 'chg-merged', headSha: 'aaa1111' }] },
      { id: mPending, kind: 'image', caption: 'Pending shot', at: t(22), changes: [{ changeId: 'chg-pending', headSha: 'bbb2222' }] },
    ],
  });
  assert.equal(withPendingMedia.asBuilt?.label, 'Built on this branch');
  assert.equal(withPendingMedia.asBuilt?.targetChange?.id, 'chg-pending');
  assert.equal(withPendingMedia.asBuilt?.targetChange?.branch, 'chowed/new-gallery');
  assert.equal(withPendingMedia.asBuilt?.hasNewerActiveChangeWithoutMedia, false);
  assert.equal(withPendingMedia.asBuilt?.scenarios.length, 1);
  assert.equal(withPendingMedia.asBuilt?.scenarios[0].tile?.key, mPending);

  // Newer active change with 0 media falls back to latest merged change with hasNewerActiveChangeWithoutMedia=true.
  const emptyPending = deriveVisualAids({
    teamWork: {
      sourceChanges: [
        { id: 'chg-merged', state: 'merged', sourceBranch: 'feat/old', title: 'Old merged', raisedAt: t(5), approvedAt: t(10), headSha: 'aaa1111' },
        { id: 'chg-empty', state: 'pending', sourceBranch: 'chowed/wip', title: 'WIP branch', raisedAt: t(30), updatedAt: t(35), headSha: 'ccc3333' },
      ],
    },
    media: [
      { id: mMerged, kind: 'image', caption: 'Merged shot', at: t(8), changes: [{ changeId: 'chg-merged', headSha: 'aaa1111' }] },
    ],
  });
  assert.equal(emptyPending.asBuilt?.label, 'As-built UX');
  assert.equal(emptyPending.asBuilt?.targetChange?.id, 'chg-merged');
  assert.equal(emptyPending.asBuilt?.targetChange?.isMerged, true);
  assert.equal(emptyPending.asBuilt?.hasNewerActiveChangeWithoutMedia, true);
  assert.equal(emptyPending.asBuilt?.scenarios[0].tile?.key, mMerged);
});

test('deriveVisualAids matches unpaired side=before/after and untagged Before:/After: prefixes while preserving standalone images and videos', () => {
  const b1 = uuid(201);
  const a1 = uuid(202);
  const b2 = uuid(203);
  const a2 = uuid(204);
  const s1 = uuid(205);
  const v1 = uuid(206);

  const aids = deriveVisualAids({
    teamWork: {
      sourceChanges: [
        { id: 'chg-mix', state: 'pending', sourceBranch: 'feat/mix', raisedAt: t(1), updatedAt: t(10), headSha: 'ddd4444' },
      ],
    },
    media: [
      // Unpaired explicit side=before/after (no `pair` field)
      { id: b1, kind: 'image', side: 'before', caption: 'Before: Settings form layout desktop', at: t(2), width: 1440, height: 900, changes: [{ changeId: 'chg-mix', headSha: 'ddd4444' }] },
      { id: a1, kind: 'image', side: 'after', caption: 'After: Settings form layout desktop with validation', at: t(3), width: 1440, height: 900, changes: [{ changeId: 'chg-mix', headSha: 'ddd4444' }] },
      // Untagged Before:/After: caption prefix (no `side`, no `pair`)
      { id: b2, kind: 'image', caption: 'Before: Billing card empty state', at: t(4), width: 1200, height: 800, changes: [{ changeId: 'chg-mix', headSha: 'ddd4444' }] },
      { id: a2, kind: 'image', caption: 'After: Billing card empty state', at: t(5), width: 1200, height: 800, changes: [{ changeId: 'chg-mix', headSha: 'ddd4444' }] },
      // Standalone single state
      { id: s1, kind: 'image', caption: 'New confirmation modal state', at: t(6), width: 1200, height: 800, changes: [{ changeId: 'chg-mix', headSha: 'ddd4444' }] },
      // Video walkthrough
      { id: v1, kind: 'video', source: 'walkthrough', caption: 'End-to-end checkout flow', at: t(7), changes: [{ changeId: 'chg-mix', headSha: 'ddd4444' }] },
    ],
  });

  assert.equal(aids.asBuilt?.scenarios.length, 4);
  const pairs = aids.asBuilt?.scenarios.filter(s => s.kind === 'before_after') ?? [];
  const singles = aids.asBuilt?.scenarios.filter(s => s.kind === 'single') ?? [];
  const videos = aids.asBuilt?.scenarios.filter(s => s.kind === 'video') ?? [];
  assert.equal(pairs.length, 2);
  assert.equal(singles.length, 1);
  assert.equal(videos.length, 1);

  // Dual captions exposed when before and after captions differ; single when identical.
  const settingsPair = pairs.find(p => p.before?.key === b1);
  assert.ok(settingsPair);
  assert.equal(settingsPair.after?.key, a1);
  assert.equal(settingsPair.hasDistinctCaptions, true);
  assert.equal(settingsPair.beforeCaption, 'Settings form layout desktop');
  assert.equal(settingsPair.afterCaption, 'Settings form layout desktop with validation');

  const billingPair = pairs.find(p => p.before?.key === b2);
  assert.ok(billingPair);
  assert.equal(billingPair.after?.key, a2);
  assert.equal(billingPair.hasDistinctCaptions, false);
  assert.equal(billingPair.caption, 'Billing card empty state');
});

test('deriveVisualAids partitions standalone items strictly by headSha, preserves cross-SHA explicit pairs, and surfaces stale SHA hint', () => {
  const pairBefore = uuid(301);
  const pairAfterOld = uuid(302);
  const pairAfterNew = uuid(303);
  const oldSingle = uuid(304);
  const ciRun1 = uuid(305);
  const ciRun2 = uuid(306);

  const aids = deriveVisualAids({
    teamWork: {
      sourceChanges: [
        { id: 'chg-sha', state: 'pending', sourceBranch: 'feat/sha', raisedAt: t(1), updatedAt: t(60), headSha: '9999999deadbeef' },
      ],
    },
    media: [
      // Explicit pair: before captured on sha1 at t(5), after updated on sha2 at t(45) (>2m apart!)
      { id: pairBefore, kind: 'image', side: 'before', pair: 'p-header', caption: 'Header', at: t(5), width: 1440, height: 900, changes: [{ changeId: 'chg-sha', headSha: '1111111aaaa' }] },
      { id: pairAfterOld, kind: 'image', side: 'after', pair: 'p-header', caption: 'Header', at: t(6), width: 1440, height: 900, changes: [{ changeId: 'chg-sha', headSha: '1111111aaaa' }] },
      { id: pairAfterNew, kind: 'image', side: 'after', pair: 'p-header', caption: 'Header', at: t(45), width: 1440, height: 900, changes: [{ changeId: 'chg-sha', headSha: '2222222bbbb' }] },
      // Standalone items: old sha1 vs 25-minute CI run on sha2 (must NOT split sha2!)
      { id: oldSingle, kind: 'image', caption: 'Old modal', at: t(7), width: 1200, height: 800, changes: [{ changeId: 'chg-sha', headSha: '1111111aaaa' }] },
      { id: ciRun1, kind: 'image', caption: 'Modal step 1', at: t(20), width: 1200, height: 800, changes: [{ changeId: 'chg-sha', headSha: '2222222bbbb' }] },
      { id: ciRun2, kind: 'image', caption: 'Modal step 2', at: t(46), width: 1200, height: 800, changes: [{ changeId: 'chg-sha', headSha: '2222222bbbb' }] },
    ],
  });

  // Explicit pair preserves older `before` with newer `after`.
  const headerPair = aids.asBuilt?.scenarios.find(s => s.kind === 'before_after');
  assert.equal(headerPair?.before?.key, pairBefore);
  assert.equal(headerPair?.after?.key, pairAfterNew);

  // Both CI run shots on sha2 stay together (26 min gap not split), while oldSingle on sha1 is in earlierMediaCount.
  const singles = aids.asBuilt?.scenarios.filter(s => s.kind === 'single').map(s => s.tile?.key);
  assert.deepEqual(singles?.sort(), [ciRun1, ciRun2].sort());
  assert.equal(aids.asBuilt?.earlierMediaCount, 2); // pairAfterOld + oldSingle

  // Stale SHA hint: captured at 2222222bbbb, branch head is 9999999deadbeef.
  assert.equal(aids.asBuilt?.capturedAtSha, '2222222bbbb');
  assert.equal(aids.asBuilt?.branchHeadSha, '9999999deadbeef');
  assert.equal(aids.asBuilt?.isStale, true);
});

test('deriveVisualAids excludes standalone evidence.html posterId images while preserving paired images and Proposed UX HTML prototypes', () => {
  const standalonePoster = uuid(401);
  const pairedPoster = uuid(402);
  const pairedBefore = uuid(403);
  const evHtml1 = uuid(404);
  const evHtml2 = uuid(405);
  const arbitraryHtml = uuid(406);
  const protoHtml = uuid(407);

  const aids = deriveVisualAids({
    media: [
      { id: protoHtml, kind: 'html', caption: 'Interactive prototype: Gallery', at: t(1) },
      { id: standalonePoster, kind: 'image', caption: 'Evidence report thumbnail', at: t(10), width: 1200, height: 800 },
      { id: evHtml1, kind: 'html', caption: 'evidence.html', posterId: standalonePoster, at: t(10.1) },
      { id: pairedBefore, kind: 'image', side: 'before', pair: 'p-reused', caption: 'Reused pair', at: t(11), width: 1200, height: 800 },
      { id: pairedPoster, kind: 'image', side: 'after', pair: 'p-reused', caption: 'Reused pair', at: t(11.1), width: 1200, height: 800 },
      { id: evHtml2, kind: 'html', caption: 'Verification report', posterId: pairedPoster, at: t(11.2) },
      { id: arbitraryHtml, kind: 'html', caption: 'Interactive chart output', at: t(12) },
    ],
  });

  // Proposed UX HTML prototype is untouched.
  assert.equal(aids.proposed?.tile.key, protoHtml);

  // As-built excludes all HTML and standalone poster, but keeps pairedPoster so the pair never breaks.
  assert.equal(aids.asBuilt?.scenarios.length, 1);
  assert.equal(aids.asBuilt?.scenarios[0].kind, 'before_after');
  assert.equal(aids.asBuilt?.scenarios[0].before?.key, pairedBefore);
  assert.equal(aids.asBuilt?.scenarios[0].after?.key, pairedPoster);
});

test('deriveVisualAids shows picture pages on a change as before/after pairs, and never a report', () => {
  const change = { id: 'chg-1', state: 'merged', title: 'Closed threads say why', headSha: 'abc1234', approvedAt: t(9) };
  const changes = [{ changeId: 'chg-1', headSha: 'abc1234' }];
  const page = (n, caption, extra) => ({ id: uuid(n), kind: 'html', caption, at: t(8 + n / 1000), changes, ...extra });
  const pictures = [
    page(601, 'Before, live: a finished thread reads Closed on the Slack card'),
    page(602, 'After, live: the Slack card reads Finished'),
    page(603, 'Before, live: the web thread page reads Closed'),
    page(604, 'After, live: the web thread page reads Finished'),
    page(605, 'After, live: Slack asks for the reason and the replacing thread'),
    page(606, 'After, live: the Slack side panel after closing'),
  ];
  const reports = [
    page(607, 'evidence.html'),
    page(608, 'After: verification report'),
    page(609, 'Everything that ran, in numbers'),
    page(610, 'After the run we counted everything'),
    page(611, 'After: a page on no change', { changes: undefined }),
  ];
  const aidsFor = media => deriveVisualAids({ media, teamWork: { sourceChanges: [change] } }).asBuilt;

  const shown = aidsFor([...pictures, ...reports]).scenarios;
  assert.deepEqual(
    shown.map(s => [s.kind, s.before?.key ?? null, (s.after ?? s.tile).key]).sort(),
    [
      ['before_after', uuid(601), uuid(602)],
      ['before_after', uuid(603), uuid(604)],
      ['single', null, uuid(605)],
      ['single', null, uuid(606)],
    ],
  );
  assert.ok(shown.every(s => (s.after ?? s.tile).kind === 'html'));
  assert.equal(shown.find(s => s.before?.key === uuid(603)).label, 'the web thread page reads Finished');
  assert.equal(aidsFor(reports), null);

  // An explicit side and pair is used before the words of the caption.
  const [pair] = aidsFor([
    page(612, 'Card', { side: 'before', pair: 'card' }),
    page(613, 'Another name', { side: 'after', pair: 'card' }),
  ]).scenarios;
  assert.deepEqual([pair.kind, pair.before.key, pair.after.key], ['before_after', uuid(612), uuid(613)]);
});

test('deriveVisualAids guards against empty scenarioKey collisions when >2 untitled light/dark scenarios exist', () => {
  const aids = deriveVisualAids({
    media: [
      { id: uuid(501), kind: 'image', caption: 'Light', at: t(10), width: 1200, height: 800 },
      { id: uuid(502), kind: 'image', caption: 'Dark', at: t(10.1), width: 1200, height: 800 },
      { id: uuid(503), kind: 'image', caption: 'Light mode', at: t(10.2), width: 1200, height: 800 },
    ],
  });
  assert.equal(aids.asBuilt?.scenarios.length, 3);
  assert.equal(aids.asBuilt?.scenarios.some(s => s.variants), false);
});

test('deriveMilestoneArtifacts links media via item.changes', () => {
  const shotId = uuid(601);
  const thread = {
    id: 'th-item-changes',
    projectId: 'proj-sys',
    title: 'Item changes linkage',
    media: [
      { id: shotId, kind: 'image', caption: 'Branch proof', at: t(50), changes: [{ changeId: 'chg-explicit', headSha: 'abc1234' }] },
    ],
    conversation: [],
    teamWork: {
      sourceChanges: [
        { id: 'chg-explicit', title: 'Explicit change', state: 'pending', raisedAt: t(1), updatedAt: t(2) },
      ],
      questions: [],
    },
    members: [],
    records: { artifacts: [] },
    knowledgeProposals: [],
  };
  const milestones = threadMilestones(thread);
  const artifacts = deriveMilestoneArtifacts(thread, milestones);
  assert.deepEqual(artifacts['change:chg-explicit']?.map(tile => tile.key), [shotId]);
});
