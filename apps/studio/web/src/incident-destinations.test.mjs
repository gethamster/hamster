import test from 'node:test';
import assert from 'node:assert/strict';
import { incidentAlertSummary, isProductionEnvironment, nobodyIsTold, NOBODY_TOLD } from './incident-destinations.mjs';

test('production is production or prod, ignoring case and spaces', () => {
  for (const value of ['production', ' Prod ', 'PRODUCTION']) assert.equal(isProductionEnvironment(value), true);
  for (const value of ['staging', 'production-eu', '', undefined]) assert.equal(isProductionEnvironment(value), false);
});

test('all three off means nobody is told', () => {
  const off = { slackConnected: true, notifyAdmins: false, notifyAdders: false, channel: null };
  assert.equal(nobodyIsTold(off), true);
  assert.equal(incidentAlertSummary(off), 'nobody');
  assert.match(NOBODY_TOLD, /^Nobody is told\./);
  assert.equal(nobodyIsTold({ ...off, channel: { id: 'C1', name: 'ops' } }), false);
  assert.equal(incidentAlertSummary({ ...off, notifyAdmins: true, notifyAdders: true, channel: { id: 'C1', name: 'ops' } }), 'admins and adder by DM, #ops');
  assert.equal(incidentAlertSummary({ ...off, slackConnected: false, notifyAdmins: true }), 'nobody until Slack is connected');
});
