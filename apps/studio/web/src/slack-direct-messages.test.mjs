import test from 'node:test';
import assert from 'node:assert/strict';
import { askProjectText, directMessagesHelp } from './slack-direct-messages.mjs';

test('an unlinked member is told Slack is not linked and how to link it', () => {
  assert.match(directMessagesHelp({ linked: false, enabled: false, adminEnabled: false }), /^Slack isn't linked\./);
  assert.match(directMessagesHelp(null), /^Slack isn't linked\./);
});

test('the admin setting off is said before the member\'s own choice', () => {
  assert.match(directMessagesHelp({ linked: true, enabled: true, adminEnabled: false }), /admin turned off direct messages/);
});

test('the ask project is named, and where an admin changes it', () => {
  assert.equal(askProjectText(''), '');
  assert.equal(askProjectText(null), '');
  assert.equal(askProjectText('System'), 'Asks run in System. An admin changes that project in Organization → Agents.');
});

test('a linked member sees what the switch does now', () => {
  assert.match(directMessagesHelp({ linked: true, enabled: true, adminEnabled: true }), /sends you questions/);
  assert.match(directMessagesHelp({ linked: true, enabled: false, adminEnabled: true }), /does not send you questions/);
});
