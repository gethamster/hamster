import assert from 'node:assert/strict';
import test from 'node:test';
import { accessSummary, filterGrants, groupGrants, isExpired, roleLabel, roleOptions } from './admin/access-grants.mjs';

const now = Date.parse('2026-12-18T12:00:00Z');
const grant = (id, subject, role, extra = {}) => ({
  id, subject_type: subject.startsWith('g') ? 'group' : 'user', subject_id: subject, roleName: role,
  effect: 'allow', depth: 0, delegable: false, canRevoke: true, expires_at: null, ...extra,
});
const grants = [
  grant('1', 'u-bo', 'Contributor'),
  grant('2', 'g-eng', 'Read', { depth: 1, scopeName: 'Acme' }),
  grant('3', 'u-al', 'Read', { depth: 1, scopeName: 'Acme' }),
  grant('4', 'u-al', 'Admin'),
  grant('5', 'u-bo', 'Owner: Foundry', { effect: 'deny', expires_at: '2026-12-01T00:00:00Z' }),
];
const names = { 'u-al': 'Al', 'u-bo': 'Bo', 'g-eng': 'Engineering' };
const name = item => names[item.subject_id];

test('groups by subject: people by name, then groups; direct grants before inherited', () => {
  const groups = groupGrants(grants, { name, email: item => item.subject_id === 'u-al' ? 'al@example.com' : null });
  assert.deepEqual(groups.map(group => [group.name, group.isGroup, group.email, group.grants.map(item => item.id)]), [
    ['Al', false, 'al@example.com', ['4', '3']],
    ['Bo', false, '', ['1', '5']],
    ['Engineering', true, '', ['2']],
  ]);
});

test('filters hide inherited grants and keep one role', () => {
  assert.deepEqual(filterGrants(grants, { showInherited: true, role: '' }).map(item => item.id), ['1', '2', '3', '4', '5']);
  assert.deepEqual(filterGrants(grants, { showInherited: false, role: '' }).map(item => item.id), ['1', '4', '5']);
  assert.deepEqual(filterGrants(grants, { showInherited: true, role: 'Read' }).map(item => item.id), ['2', '3']);
  assert.deepEqual(filterGrants(grants, { showInherited: false, role: 'Owner' }).map(item => item.id), ['5']);
});

test('role options use shown role names, once each', () => {
  assert.equal(roleLabel('Owner: Foundry'), 'Owner');
  assert.deepEqual(roleOptions(grants), ['Admin', 'Contributor', 'Owner', 'Read']);
});

test('summary counts every grant and says how many are shown', () => {
  assert.equal(isExpired(grants[4], now), true);
  assert.equal(isExpired(grants[0], now), false);
  assert.equal(accessSummary(grants, 3, now), '2 people · 1 group · 5 grants · 2 inherited · 1 denied · 1 expired — showing 3 of 5');
  assert.equal(accessSummary([grants[0]], 1, now), '1 person · 0 groups · 1 grant · 0 inherited · 0 denied · 0 expired — showing 1 of 1');
});
