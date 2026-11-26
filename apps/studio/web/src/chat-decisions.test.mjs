import { test } from "node:test";
import assert from "node:assert/strict";
import { botAction, decisionQuery, labelsFor, precisionLine } from "./chat-decisions.mjs";

const all = { posted: 'all', outcome: 'all', labelled: 'all', nearThreshold: false, since: '' };

test("a posted note is judged helpful or not, a silent decision right or missed", () => {
  assert.deepEqual(labelsFor({ posted: true }).map(l => l.value), ['helpful', 'not_helpful']);
  assert.deepEqual(labelsFor({ posted: false }).map(l => l.value), ['correct_silence', 'should_have_posted']);
});

test("the query holds only the filters that are set", () => {
  assert.equal(decisionQuery(all), '');
  const query = decisionQuery({ ...all, posted: 'silent', outcome: 'decided', labelled: 'unlabelled', nearThreshold: true }, { beforeAt: '2026-11-23T10:00:00Z', beforeId: 'id-1' });
  const parsed = new URLSearchParams(query);
  assert.deepEqual([...parsed.keys()].sort(), ['beforeAt', 'beforeId', 'labelled', 'nearThreshold', 'outcome', 'posted']);
  assert.equal(parsed.get('posted'), 'false');
  assert.equal(parsed.get('labelled'), 'false');
  assert.ok(!Number.isNaN(Date.parse(new URLSearchParams(decisionQuery({ ...all, since: '2026-11-20' })).get('from'))));
});

test("the page says what the bot did in one sentence", () => {
  assert.equal(botAction({ posted: true, outcome: 'decided', shouldEngage: true }), 'Posted a note in the thread.');
  assert.equal(botAction({ posted: false, outcome: 'vetoed', shouldEngage: false, reason: 'no_candidate' }), 'Nothing in the knowledge matched.');
  assert.equal(botAction({ posted: false, outcome: 'failed', shouldEngage: false }), 'The decision model failed, so the bot stayed silent.');
  assert.match(botAction({ posted: false, outcome: 'decided', shouldEngage: true, suppressedReason: 'react_not_available' }), /reaction/);
  assert.match(botAction({ posted: false, outcome: 'decided', shouldEngage: true, suppressedReason: 'channel_ambient_shadow' }), /shadow/);
  assert.match(botAction({ posted: false, outcome: 'decided', shouldEngage: false, suppressedReason: 'channel_ambient_shadow' }), /shadow/);
  assert.match(botAction({ posted: false, outcome: 'decided', shouldEngage: true, suppressedReason: 'muted' }), /muted/);
});

test("precision needs a labelled note", () => {
  assert.equal(precisionLine({ posted: 0, postedLabelled: 0, helpful: 0, precision: null }), 'The bot has posted no notes yet.');
  assert.equal(precisionLine({ posted: 3, postedLabelled: 0, helpful: 0, precision: null }), 'Label posted notes to see how many were helpful.');
  assert.equal(precisionLine({ posted: 5, postedLabelled: 4, helpful: 3, precision: 0.75 }), '3 of 4 labelled notes were helpful (75%). 1 posted note is not labelled.');
});
