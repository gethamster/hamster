import test from 'node:test';
import assert from 'node:assert/strict';
import { formatHistoryDate, historyTimeline } from './history-timeline.mjs';
const at = '2026-10-01T12:00:00Z';
const events = [
  { title: 'Brief agreed · handed to Delivery', revision: 1, at },
  { title: 'Prototype v1 ready', revision: 1, at },
];
const artifacts = [
  { id: 'brief', title: 'Brief', kind: 'brief', revision: 1, at },
  { id: 'code', title: 'Implementation', kind: 'implementation', revision: 1, at },
];
test('creation links belong to their matching event even at identical timestamps', () => {
  const rows = historyTimeline(events, artifacts);
  // A saved brief is a retired type: it keeps its own creation row instead of joining the milestone.
  assert.deepEqual(rows.map(row => row.title), ['Brief created', 'Prototype v1 ready', 'Brief agreed · handed to Delivery']);
  assert.deepEqual(rows.map(row => row.files.map(file => file.id)), [['brief'], ['code'], []]);
});
test('custom and unmatched migrated files retain creation events in date order', () => {
  const rows = historyTimeline([], artifacts, [{ id: 'custom', title: 'Checklist', at: '2026-10-02T12:00:00Z' }]);
  assert.deepEqual(rows.map(row => row.files[0].id), ['custom', 'code', 'brief']);
  assert.equal(rows[0].title, 'Checklist created');
});
test('same-time unrelated events do not acquire files and revision must match', () => {
  const rows = historyTimeline([...events, { title: 'Approval requested · v1', revision: 1, at }], [...artifacts, { ...artifacts[1], id: 'v2', revision: 2 }]);
  assert.equal(rows.flatMap(row => row.files).length, 3);
  assert.deepEqual(rows.find(row => row.title.startsWith('Approval')).files, []);
  assert.deepEqual(rows.find(row => row.title === 'Implementation created').files.map(file => file.id), ['v2']);
});
test('source records are unchanged and empty history is empty', () => {
  const before = JSON.stringify({ events, artifacts });
  historyTimeline(events, artifacts);
  assert.equal(JSON.stringify({ events, artifacts }), before);
  assert.deepEqual(historyTimeline([], []), []);
});

test('history date puts the month before an ordinal day and omits the year', () => {
  for (const [day, suffix] of [[1,'st'],[2,'nd'],[3,'rd'],[4,'th'],[11,'th'],[12,'th'],[13,'th'],[21,'st'],[22,'nd'],[23,'rd'],[24,'th'],[31,'st']]) {
    assert.equal(formatHistoryDate(new Date(2026,9,day,16,28,59)), `Oct ${day}${suffix}, 4:28PM`);
  }
  assert.equal(formatHistoryDate(new Date(2027,10,24,15,37)), 'Nov 24th, 3:37PM');
});

test('history date keeps local time with minute precision and compact AM/PM', () => {
  for (const [hour, time] of [[0,'12:07AM'],[11,'11:07AM'],[12,'12:07PM'],[23,'11:07PM']]) {
    const local = new Date(2026,10,24,hour,7,59);
    assert.equal(formatHistoryDate(local.toISOString()), `Nov 24th, ${time}`);
  }
  assert.equal(formatHistoryDate('invalid'), '');
});

test('individual approvals appear once with their own names and times', () => {
  const signoffs = [{actor:'owner',revision:2,at:'2026-10-01T12:01:00Z'}, {actor:'sam',revision:2,at:'2026-10-01T12:02:00Z'}];
  const rows = historyTimeline([], [], [], { members:[{id:'owner',name:'You'},{id:'sam',name:'Sam'}], signoffs, approvals:[{revision:2,status:'approved',signoffs}] });
  assert.deepEqual(rows.map(row => row.title), ['Sam approved release v2','You approved release v2']);
  assert.deepEqual(rows.map(row => row.at), [signoffs[1].at,signoffs[0].at]);
});
test('single approver uses approved time, pending requests do not count as approval', () => {
  const rows = historyTimeline([], [], [], { members:[{id:'owner',name:'You'}], approvals:[{revision:1,status:'approved',approvedBy:'owner',approvedAt:at},{revision:2,status:'pending',at}] });
  assert.deepEqual(rows.map(row => row.title), ['You approved release v1']);
});
test('first signoff appears while the second approval is still pending', () => {
  const rows = historyTimeline([], [], [], { members:[{id:'owner',name:'You'}], signoffs:[{actor:'owner',revision:2,at}], approvals:[{revision:2,status:'pending',at}] });
  assert.equal(rows.length, 1);
  assert.equal(rows[0].title, 'You approved release v2');
});
test('lifecycle history preserves individual version decisions and deduplicates replay', () => {
 const event={id:'review-v2-owner',text:'You approved v2',versionId:'v2',at};
 const rows=historyTimeline([],[],[],{lifecycleEvents:[event,event]});
 assert.equal(rows.length,1);
 assert.equal(rows[0].title,'You approved v2');
 assert.equal(rows[0].versionId,'v2');
});

test('historical artifact approvals remain attached to their version without duplicate files', () => {
  const current = {id: 'brief', title: 'Brief', body: 'New', at, version: 2, status: 'pending', reviews: [],
    versions: [{id: 'brief', title: 'Brief', body: 'Original', version: 1, reviews: [{reviewerId: 'sam', status: 'approved', approvedAt: at}]}]};
  const rows = historyTimeline([], [artifacts[0]], [current], {members: [{id: 'sam', name: 'Sam'}]});
  assert.equal(rows.filter(row => row.id === 'artifact:brief').length, 1);
  const approval = rows.find(row => row.id.startsWith('artifact-review:'));
  assert.equal(approval.title, 'Sam approved Brief v1');
  assert.equal(approval.files[0].body, 'Original');
});

test('stored review events each show in history with their comment', () => {
  const event = (id, status, comment, eventAt) => ({id, version: 1, reviewerId: 'owner', status, comment, at: eventAt});
  const artifact = {id: 'fixture-artifact', title: 'Brief', body: 'Original', approverId: 'owner', status: 'pending', at: '2026-10-01T16:00:00.000Z',
    reviews: [{reviewerId: 'owner', status: 'changes_requested', at: '2026-10-01T16:00:00.000Z', comment: 'Revise the brief', decidedAt: '2026-10-01T16:03:00.000Z'}],
    reviewEvents: [
      event('event-1', 'approved', 'Original decision', '2026-10-01T16:01:00.000Z'),
      event('event-2', 'withdrawn', '', '2026-10-01T16:02:00.000Z'),
      event('event-3', 'changes_requested', 'Revise the brief', '2026-10-01T16:03:00.000Z'),
    ]};
  const history = historyTimeline([], [], [artifact], {members: [{id: 'owner', name: 'You', role: 'owner'}]});
  assert.equal(history.filter(row => row.id.startsWith('artifact-review:')).length, 3);
  assert.ok(history.some(row => row.comment === 'Original decision'));
});
