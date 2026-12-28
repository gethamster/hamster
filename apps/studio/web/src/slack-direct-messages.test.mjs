import test from 'node:test';
import assert from 'node:assert/strict';
import { SLACK_NOT_LINKED, slackNotificationLevels } from './slack-direct-messages.mjs';

test('an unlinked member is told Slack is not linked and how to link it', () => {
  assert.match(SLACK_NOT_LINKED, /^Slack isn't linked\. In Slack, send \/hamster updates /);
});

test('the Slack row says Home only where an agent connection says None', () => {
  const levels = [{ value: 'balanced', label: 'Balanced', meaning: 'Questions.' }, { value: 'none', label: 'None', meaning: 'No updates.' }];
  const slack = slackNotificationLevels(levels);
  assert.equal(slack[0], levels[0]);
  assert.equal(slack[1].label, 'Home only');
  assert.match(slack[1].meaning, /^No direct messages\. .*Home in Slack\.$/);
  assert.equal(levels[1].label, 'None');
  assert.equal(slackNotificationLevels(undefined), undefined);
});
