import assert from 'node:assert/strict';
import test from 'node:test';
import {
  activityItems,
  classifyCommentMilestone,
  classifyMediaMilestone,
  isKeyMediaCard,
  isKeyTimelineEvent,
  messageMilestone,
  milestoneActionLabel,
  resolveMilestoneMessageIndex,
  summaryMilestones,
  threadMilestones,
} from './thread-milestones.mjs';

const t = minutes => new Date(Date.parse('2026-12-09T10:00:00Z') + minutes * 60_000).toISOString();

test('evidence.html and verification HTML artifacts are NEVER classified as proposed_ux or as_built_ux', () => {
  const evidenceItems = [
    { id: 'm1', kind: 'html', caption: 'evidence.html — verification report', at: t(1) },
    { id: 'm2', kind: 'html', caption: 'Before/After comparison of thread layout', at: t(2) },
    { id: 'm3', kind: 'html', caption: 'Benchmark: scroll latency and perf results', at: t(3) },
    { id: 'm4', kind: 'html', caption: 'As-built UI walkthrough', at: t(4) },
    { id: 'm5', kind: 'html', caption: 'Regression test results for timeline', at: t(5) },
  ];
  for (const item of evidenceItems) {
    assert.equal(classifyMediaMilestone(item), null, `expected null (excluded) for: ${item.caption}`);
  }

  // Generic HTML without design-specific cues before any change must NOT become proposed_ux.
  assert.equal(classifyMediaMilestone({ id: 'm6', kind: 'html', caption: 'Quarterly status report', at: t(6) }), null);
  // Bare "proposal" (not UX/layout proposal) must NOT become proposed_ux.
  assert.equal(classifyMediaMilestone({ id: 'm7', kind: 'html', caption: 'Database migration proposal', at: t(7) }), null);

  // Thread with evidence.html uploaded before its first change: zero proposed_ux and zero as_built_ux milestones.
  const thread = {
    id: 'th-ev',
    title: 'Verification thread',
    media: [{ id: 'ev-1', kind: 'html', caption: 'evidence.html — light and dark check', by: 'Alex', byId: 'u1', at: t(2) }],
    teamWork: {
      sourceChanges: [{ id: 'chg-1', title: 'Tighten rail spacing', state: 'merged', approvedBy: 'Sam', approvedAt: t(20), raisedAt: t(10) }],
      questions: [],
    },
    conversation: [],
    records: { artifacts: [] },
    knowledgeProposals: [],
    members: [],
  };
  const ms = threadMilestones(thread);
  assert.equal(ms.filter(m => m.kind === 'proposed_ux').length, 0);
  assert.equal(ms.filter(m => m.kind === 'as_built_ux').length, 0);
});

test('explicit data.milestone takes precedence over heuristics', () => {
  const mediaById = new Map([
    ['m-after', { id: 'm-after', kind: 'image', side: 'after', caption: 'After · new header', at: t(5) }],
  ]);

  // Even when attached media has side=after, explicit milestone=proposed_ux wins.
  const explicitProposed = {
    entryId: 'e1',
    kind: 'comment',
    at: t(5),
    body: 'Sharing evidence-style capture as an explicit proposed UX direction',
    by: { memberId: 'u1', name: 'Alex' },
    data: { milestone: 'proposed_ux', mediaIds: ['m-after'] },
  };
  assert.equal(classifyCommentMilestone(explicitProposed, mediaById), 'proposed_ux');

  const explicitDecision = {
    entryId: 'e2',
    kind: 'comment',
    at: t(6),
    body: 'Routine looking text',
    by: { memberId: 'u2', name: 'Sam' },
    data: { milestone: 'decision' },
  };
  assert.equal(classifyCommentMilestone(explicitDecision, mediaById), 'decision');

  const explicitReview = {
    entryId: 'e3',
    kind: 'comment',
    at: t(7),
    body: 'Notes on the layout',
    by: { memberId: 'u2', name: 'Sam' },
    data: { milestone: 'review' },
  };
  assert.equal(classifyCommentMilestone(explicitReview, mediaById), 'review');

  // Unknown explicit values fall back cleanly to heuristics.
  const unknownExplicit = {
    entryId: 'e4',
    kind: 'comment',
    at: t(8),
    body: 'Looks good — ready to merge',
    by: { memberId: 'u2', name: 'Sam' },
    data: { milestone: 'not_a_real_kind' },
  };
  assert.equal(classifyCommentMilestone(unknownExplicit, mediaById), 'review');
});

test('side=after and walkthrough classify as as_built_ux; design-specific phrases classify as proposed_ux', () => {
  assert.equal(classifyMediaMilestone({ id: 'a1', kind: 'image', side: 'after', caption: 'Thread header', at: t(1) }), 'as_built_ux');
  assert.equal(classifyMediaMilestone({ id: 'a2', kind: 'image', source: 'walkthrough', caption: 'Step 1', at: t(2) }), 'as_built_ux');
  assert.equal(classifyMediaMilestone({ id: 'a3', kind: 'image', side: 'before', caption: 'Thread header', at: t(3) }), null);

  const proposedCaptions = [
    'Proposed UX: milestone summary card',
    'UX proposal for Activity tab',
    'Interactive prototype of thread rail',
    'Wireframe for compact header toggle',
    'Mockup of dark mode badges',
    'Design concept for key events filter',
    'Layout proposal for work panel',
  ];
  for (const caption of proposedCaptions) {
    assert.equal(classifyMediaMilestone({ id: 'p', kind: 'html', caption, at: t(4) }), 'proposed_ux', `expected proposed_ux for: ${caption}`);
  }

  // If an HTML caption mentions BOTH "prototype" and "evidence", it is excluded as a verification artifact.
  assert.equal(
    classifyMediaMilestone({ id: 'p-ev', kind: 'html', caption: 'Verification evidence for prototype layout', at: t(5) }),
    null,
  );
});

test('conversational prose mentioning evidence.html or as-built/prototype is not misclassified; headings and explicit tags work', () => {
  const mediaById = new Map([
    ['m-ev', { id: 'm-ev', kind: 'html', caption: 'evidence.html — Thread Visual Overview', at: t(1) }],
    ['m-after', { id: 'm-after', kind: 'image', side: 'after', caption: 'Overview light', at: t(2) }],
    ['m-walk', { id: 'm-walk', kind: 'image', source: 'walkthrough', caption: 'Step 1', at: t(3) }],
    ['m-generic', { id: 'm-generic', kind: 'image', caption: 'Terminal output', at: t(4) }],
  ]);

  // Conversational comment mentioning feedback / as-built / evidence.html / ready for review must NOT become as_built_ux.
  assert.equal(
    classifyCommentMilestone({
      entryId: 'c1',
      kind: 'comment',
      at: t(5),
      body: 'Hey @Max — took your feedback and pushed the as-built update. Updated evidence.html is ready for review.',
      data: { mediaIds: ['m-ev'] },
    }, mediaById),
    null,
  );
  assert.equal(
    classifyCommentMilestone({
      entryId: 'c2',
      kind: 'comment',
      at: t(6),
      body: 'Verified after pushing the fix — screenshot attached for reference.',
      data: { mediaIds: ['m-generic'] },
    }, mediaById),
    null,
  );
  // Conversational prose mentioning prototype/mockup must NOT become proposed_ux.
  assert.equal(
    classifyCommentMilestone({
      entryId: 'c3',
      kind: 'comment',
      at: t(7),
      body: 'Hey @Max — I checked the prototype and mockup notes and updated spacing.',
    }, mediaById),
    null,
  );

  // Explicit heading/prefix comments classify when not referencing evidence.html.
  assert.equal(
    classifyCommentMilestone({
      entryId: 'c4',
      kind: 'comment',
      at: t(8),
      body: '## As-built UX\nShipped the updated header with before/after shots.',
    }, mediaById),
    'as_built_ux',
  );
  assert.equal(
    classifyCommentMilestone({
      entryId: 'c5',
      kind: 'comment',
      at: t(9),
      body: 'As-built UX: see evidence.html for the verification report.',
      data: { mediaIds: ['m-ev'] },
    }, mediaById),
    null,
  );
  assert.equal(
    classifyCommentMilestone({
      entryId: 'c6',
      kind: 'comment',
      at: t(10),
      body: 'Proposed UX: compact milestone summary card',
    }, mediaById),
    'proposed_ux',
  );

  // Explicit data.milestone === 'as_built_ux' and real side='after' / source='walkthrough' media still classify as as_built_ux.
  assert.equal(
    classifyCommentMilestone({
      entryId: 'c7',
      kind: 'comment',
      at: t(11),
      body: 'Updated screenshots from staging',
      data: { milestone: 'as_built_ux' },
    }, mediaById),
    'as_built_ux',
  );
  assert.equal(
    classifyCommentMilestone({
      entryId: 'c8',
      kind: 'comment',
      at: t(12),
      body: 'Sharing the latest capture',
      data: { mediaIds: ['m-after'] },
    }, mediaById),
    'as_built_ux',
  );
  assert.equal(
    classifyCommentMilestone({
      entryId: 'c9',
      kind: 'comment',
      at: t(13),
      body: 'Sharing walkthrough frame',
      data: { mediaIds: ['m-walk'] },
    }, mediaById),
    'as_built_ux',
  );
});

test('4-row cap and overflow on an 80+ event heavy fixture with open question prioritized', () => {
  const media = [];
  // 1 proposed UX prototype
  media.push({ id: 'm-proto', kind: 'html', caption: 'Interactive prototype: Activity milestone card', by: 'Alex', byId: 'u1', at: t(2) });
  // 80 media items across multiple bursts (including before/after pairs)
  for (let i = 0; i < 80; i++) {
    media.push({
      id: `m-burst-${i}`,
      kind: 'image',
      side: i % 2 === 1 ? 'after' : 'before',
      caption: `Screen capture ${i + 1}`,
      by: 'Jordan',
      byId: 'u2',
      // Space bursts by 5 minutes every 10 images so we get 8 distinct bursts.
      at: t(15 + Math.floor(i / 10) * 5 + (i % 10) * 0.1),
    });
  }

  const sourceChanges = Array.from({ length: 6 }, (_, i) => ({
    id: `chg-${i + 1}`,
    title: `Milestone step ${i + 1}`,
    state: 'merged',
    approvedBy: 'Sam',
    approvedAt: t(20 + i * 10),
    raisedAt: t(18 + i * 10),
  }));

  const conversation = [
    {
      entryId: 'c-review',
      kind: 'comment',
      at: t(65),
      by: { memberId: 'u3', name: 'Sam' },
      about: { kind: 'change', id: 'chg-6', title: 'Milestone step 6' },
      body: 'Checked dark mode and narrow width — ready to merge.',
    },
    ...Array.from({ length: 30 }, (_, i) => ({
      entryId: `c-routine-${i}`,
      kind: 'comment',
      at: t(3 + i),
      by: { memberId: 'u2', name: 'Jordan' },
      body: `Routine progress note #${i + 1}`,
    })),
  ];

  const thread = {
    id: 'th-heavy',
    projectId: 'proj-1',
    title: 'Heavy multi-change thread',
    media,
    conversation,
    teamWork: {
      sourceChanges,
      questions: [{ id: 'q-open', question: 'Should mobile hide the count badge?', respondentId: 'u3', answer: null }],
    },
    members: [
      { id: 'u1', name: 'Alex', role: 'owner' },
      { id: 'u2', name: 'Jordan', role: 'member' },
      { id: 'u3', name: 'Sam', role: 'member' },
    ],
    records: { artifacts: [] },
    knowledgeProposals: [],
  };

  const all = threadMilestones(thread);
  assert.ok(all.length > 10, `expected >10 milestones, got ${all.length}`);

  const { visible, overflow } = summaryMilestones(all, 4);
  assert.equal(visible.length, 4);
  assert.equal(visible.length + overflow.length, all.length);
  assert.ok(overflow.length >= 6);

  // Open question must be preserved in the 4 visible rows.
  assert.ok(visible.some(m => m.kind === 'question' && m.status === 'open'), 'open question must stay visible');
  assert.ok(visible.some(m => m.kind === 'proposed_ux'), 'latest proposed_ux must stay visible');
  assert.ok(visible.some(m => m.kind === 'change'), 'latest change must stay visible');
  assert.ok(visible.some(m => m.kind === 'review'), 'latest review must stay visible');
});

test('resolveMilestoneMessageIndex maps message, media, change, and question targets cleanly', () => {
  const messages = [
    { id: 'entry:e1', at: t(1) },
    { id: 'entry:e2', at: t(5), mediaIds: ['med-proto'] },
    { id: 'entry:e3', at: t(15) },
    { id: 'entry:e4', at: t(30) },
  ];

  assert.equal(resolveMilestoneMessageIndex({ type: 'message', id: 'entry:e3', at: t(15) }, messages), 2);
  assert.equal(resolveMilestoneMessageIndex({ type: 'media', mediaId: 'med-proto', at: t(5) }, messages), 1);
  assert.equal(resolveMilestoneMessageIndex({ type: 'change', id: 'chg-1', href: null, at: t(10) }, messages), 2);
  assert.equal(resolveMilestoneMessageIndex({ type: 'question', key: 'question:q1' }, messages), 3);
  assert.equal(resolveMilestoneMessageIndex({ type: 'message', id: 'entry:e1' }, []), -1);
});

test('messageMilestone, isKeyTimelineEvent, isKeyMediaCard, and activityItems handle empty and populated threads', () => {
  assert.deepEqual(threadMilestones(null), []);
  assert.deepEqual(threadMilestones({}), []);
  assert.deepEqual(summaryMilestones([]), { visible: [], overflow: [] });
  assert.deepEqual(activityItems(null), []);

  assert.equal(
    messageMilestone({ text: 'Proposed UX for filter pills', milestone: null }, { media: [] })?.kind,
    'proposed_ux',
  );
  assert.equal(
    messageMilestone({ text: 'Evidence verification for filter pills', mediaIds: ['m1'] }, {
      media: [{ id: 'm1', kind: 'html', caption: 'evidence.html' }],
    }),
    null,
  );
  assert.equal(
    messageMilestone({ text: 'Updated capture', mediaIds: ['m2'] }, {
      media: [{ id: 'm2', kind: 'image', side: 'after', caption: 'Filter pills after' }],
    })?.kind,
    'as_built_ux',
  );
  assert.equal(
    messageMilestone({ text: 'Just checking in on CI' }, { media: [] }),
    null,
  );

  assert.equal(isKeyTimelineEvent({ kind: 'change', state: 'merged' }), true);
  assert.equal(isKeyTimelineEvent({ kind: 'change', state: 'rejected' }), false);
  assert.equal(isKeyTimelineEvent({ kind: 'person', system: true }), false);
  assert.equal(isKeyTimelineEvent({ kind: 'question' }), true);

  assert.equal(isKeyMediaCard({ label: 'Walkthrough', rows: [[{ key: '1', kind: 'image', name: 'Shot' }]] }), true);
  assert.equal(
    isKeyMediaCard(
      { label: null, rows: [[{ key: 'm1', kind: 'html', name: 'evidence.html' }]] },
      new Map([['m1', { id: 'm1', kind: 'html', caption: 'evidence.html' }]]),
    ),
    false,
  );
  assert.equal(
    isKeyMediaCard(
      { label: null, rows: [[{ key: 'm3', kind: 'image', name: 'After · Overview' }]] },
      new Map([['m3', { id: 'm3', kind: 'image', side: 'after', caption: 'Overview' }]]),
    ),
    true,
  );
  assert.equal(
    isKeyMediaCard(
      { label: null, rows: [[{ key: 'm2', kind: 'image', name: 'Random log' }]] },
      new Map([['m2', { id: 'm2', kind: 'image', caption: 'Random log' }]]),
    ),
    false,
  );
});

test('superseded proposed_ux milestones become status done when a later proposed_ux, as_built_ux, or merged change exists', () => {
  // 1. Standalone proposed_ux with only a pending change stays open.
  const openThread = {
    id: 'th-proto-open',
    title: 'Prototype still active',
    media: [
      { id: 'p1', kind: 'html', caption: 'Interactive prototype: v1', by: 'Edwin Chow', at: t(1) },
    ],
    teamWork: {
      sourceChanges: [{ id: 'chg-1', title: 'Pending build', state: 'pending', raisedAt: t(5) }],
      questions: [],
    },
    conversation: [],
    records: { artifacts: [] },
    knowledgeProposals: [],
    members: [],
  };
  const openMs = threadMilestones(openThread);
  assert.equal(openMs.find(m => m.kind === 'proposed_ux')?.status, 'open');

  // 2. Earlier proposed_ux superseded by a later proposed_ux -> earlier is done, latest stays open.
  const twoProtos = threadMilestones({
    ...openThread,
    media: [
      { id: 'p1', kind: 'html', caption: 'Interactive prototype: v1', by: 'Edwin Chow', at: t(1) },
      { id: 'p2', kind: 'html', caption: 'Interactive prototype: v2', by: 'Edwin Chow', at: t(10) },
    ],
  });
  const protoStatuses = twoProtos.filter(m => m.kind === 'proposed_ux').map(m => m.status);
  assert.deepEqual(protoStatuses, ['done', 'open']);

  // 3. Any as_built_ux on the thread settles all proposed_ux milestones to done.
  const withAsBuilt = threadMilestones({
    ...openThread,
    media: [
      { id: 'p1', kind: 'html', caption: 'Interactive prototype: v1', by: 'Edwin Chow', at: t(1) },
      { id: 'a1', kind: 'image', side: 'after', caption: 'As-built overview', by: 'Edwin Chow', at: t(15) },
    ],
  });
  assert.equal(withAsBuilt.find(m => m.kind === 'proposed_ux')?.status, 'done');

  // 4. Any merged change on the thread settles all proposed_ux milestones to done.
  const withMerged = threadMilestones({
    ...openThread,
    teamWork: {
      sourceChanges: [{ id: 'chg-1', title: 'Merged build', state: 'merged', raisedAt: t(5), approvedAt: t(12) }],
      questions: [],
    },
  });
  assert.equal(withMerged.find(m => m.kind === 'proposed_ux')?.status, 'done');
});

test('standalone media bursts group consistently when byId is undefined (real Foundry media shape)', () => {
  const thread = {
    id: 'th-burst-undef',
    title: 'Real Foundry media shape',
    media: [
      { id: 's1', kind: 'image', side: 'after', caption: 'As-built overview light 1440px', by: 'Edwin Chow', at: t(10) },
      { id: 's2', kind: 'image', side: 'after', caption: 'As-built overview dark 1440px', by: 'Edwin Chow', at: t(10.3) },
      { id: 's3', kind: 'image', side: 'after', caption: 'As-built overview mobile 390px', by: 'Edwin Chow', at: t(10.8) },
      // Different author in same window stays a separate burst.
      { id: 's4', kind: 'image', side: 'after', caption: 'As-built review check', by: 'Jordan Lee', at: t(11) },
      // Same author 10 minutes later starts a new burst.
      { id: 's5', kind: 'image', side: 'after', caption: 'As-built follow-up', by: 'Edwin Chow', at: t(21) },
    ],
    conversation: [],
    teamWork: { sourceChanges: [], questions: [] },
    records: { artifacts: [] },
    knowledgeProposals: [],
    members: [],
  };

  const asBuiltRows = threadMilestones(thread).filter(m => m.kind === 'as_built_ux');
  assert.equal(asBuiltRows.length, 3, `expected 3 grouped bursts, got ${asBuiltRows.length}`);
  assert.match(asBuiltRows[0].title, /\(\+2\)$/);
  assert.equal(asBuiltRows[1].meta.startsWith('Jordan Lee'), true);
  assert.equal(asBuiltRows[2].title, 'As-built follow-up');
});

test('a hold is marked as one in its row, and a question is not', () => {
  const rows = threadMilestones({
    id: 't', projectId: 'p', title: 'T', members: [], records: { artifacts: [] }, conversation: [],
    teamWork: { questions: [{ id: 'q1', question: 'Ship on Friday?', state: 'pending' }], sourceChanges: [] },
    holds: [{ hold_id: 'h1', holds: 'release', state: 'in_force', expires_at: '2026-12-29T10:00:00Z' }],
  }).filter(item => item.kind === 'question');
  assert.deepEqual(rows.map(row => [row.title, row.isHold]), [['Hold on release', true], ['Ship on Friday?', undefined]]);
});

test('a row’s button says what it does for that row', () => {
  const label = (kind, status, more) => milestoneActionLabel({ kind, status, ...more });
  assert.equal(label('change', 'done'), 'Open');
  assert.equal(label('change', 'wait', { waitsForChecks: true }), 'Open');
  assert.equal(label('change', 'wait'), 'Review');
  assert.equal(label('question', 'open'), 'Answer');
  assert.equal(label('question', 'done'), 'View');
  assert.equal(label('question', 'wait', { isHold: true }), 'View');
  assert.equal(label('decision', 'wait'), 'View');
});

test('a change that a check stops names that in its row, and asks nobody to review it', () => {
  const row = checksWait => threadMilestones({
    id: 't', projectId: 'p', title: 'T', members: [], records: { artifacts: [] }, conversation: [],
    teamWork: { questions: [], sourceChanges: [{ id: 'github:acme/app#1', title: 'Build', state: 'pending', raisedAt: '2026-12-25T10:00:00Z', checksWait }] },
  }).find(item => item.kind === 'change');
  const failed = row({ state: 'failed', label: 'Checks failed' });
  assert.match(failed.meta, /^Checks failed/);
  assert.equal(failed.waitsForChecks, true);
  assert.equal(failed.status, 'wait');
  assert.match(row({ state: 'pending', label: 'Waiting for build' }).meta, /^Waiting for build/);
  const ready = row(undefined);
  assert.match(ready.meta, /^Awaiting review/);
  assert.equal(ready.waitsForChecks, undefined);
});
