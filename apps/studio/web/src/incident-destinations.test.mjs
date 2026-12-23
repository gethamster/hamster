import test from 'node:test';
import assert from 'node:assert/strict';
import { incidentAlertSummary, isProductionEnvironment, nobodyIsTold, NOBODY_TOLD, routeSummary, silencedServices } from './incident-destinations.mjs';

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

test('services with their own route are told apart from everyone else', () => {
  const off = { slackConnected: true, notifyAdmins: false, notifyAdders: false, channel: null };
  const jobs = { service: 'jobs', people: [{ id: '1', name: 'Ana' }, { id: '2', name: 'Bo' }], channel: true };
  const billing = { service: 'billing', people: [{ id: '1', name: 'Ana' }], channel: false };
  assert.equal(nobodyIsTold({ ...off, routes: [] }), true);
  assert.equal(nobodyIsTold({ ...off, routes: [billing] }), false);
  assert.equal(incidentAlertSummary({ ...off, routes: [billing] }), '1 service has its own');
  assert.equal(incidentAlertSummary({ ...off, notifyAdmins: true, routes: [jobs, billing] }), 'admins by DM, 2 services have their own');
  const ops = { id: 'C1', name: 'ops' };
  assert.equal(routeSummary(jobs, ops), 'jobs: Ana and Bo by DM, #ops');
  assert.equal(routeSummary(jobs, null), 'jobs: Ana and Bo by DM, no channel chosen');
  assert.equal(routeSummary(billing, ops), 'billing: Ana by DM');
  assert.equal(routeSummary({ ...jobs, people: [] }, ops), 'jobs: #ops');
});

test('a service whose alerts go only to the channel is named when no channel is chosen', () => {
  const ops = { id: 'C1', name: 'ops' };
  const ana = [{ id: '1', name: 'Ana' }];
  const routes = [{ service: 'jobs', people: [], channel: true }, { service: 'billing', people: ana, channel: true }];
  assert.equal(silencedServices({ channel: ops, routes }), '');
  assert.equal(silencedServices({ channel: null, routes }), 'Nobody would hear when jobs fails. Choose a channel, because its alerts go there.');
  assert.match(silencedServices({ channel: null, routes: [...routes, { service: 'setup', people: [], channel: true }] }), /when jobs or setup fails/);
  assert.equal(silencedServices({ channel: null, routes: [routes[1]] }), '');
  assert.equal(silencedServices({ channel: null }), '', 'A server before routes sends none');
});
