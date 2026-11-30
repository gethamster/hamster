import test from 'node:test';
import assert from 'node:assert/strict';
import { askProjectText, directMessagesHelp } from './slack-direct-messages.mjs';

test('an unlinked member is told Slack is not linked and how to link it', () => {
  assert.match(directMessagesHelp({ linked: false, enabled: false }), /^Slack isn't linked\./);
  assert.match(directMessagesHelp(null), /^Slack isn't linked\./);
});

test('a stale adminEnabled false flag does not hide the member\'s own choice', () => {
  const help = directMessagesHelp({ linked: true, enabled: true, adminEnabled: false });
  assert.match(help, /sends you questions/);
  assert.doesNotMatch(help, /admin turned off direct messages/);
});

test('the ask project is named, and where an admin changes it', () => {
  assert.equal(askProjectText(''), '');
  assert.equal(askProjectText(null), '');
  assert.equal(askProjectText('System'), 'Asks run in System. An admin changes that project in Organization → Agents.');
});

test('a linked member sees what the switch does now', () => {
  assert.match(directMessagesHelp({ linked: true, enabled: true }), /sends you questions/);
  assert.match(directMessagesHelp({ linked: true, enabled: false }), /does not send you questions/);
});
