import test from 'node:test';
import assert from 'node:assert/strict';
import { shownAgentConnections } from './agent-connection-list.mjs';

const row = (clientId, status = 'pending') => ({ id: clientId, orgId: 'org', clientId, status, label: clientId });

test('the agent list hides Slack and the incident hand-off', () => {
  const shown = shownAgentConnections([
    row('claude', 'connected'),
    row('slack'),
    row('incident-handoff', 'connected'),
    row('other', 'revoked'),
    row('grok', 'connected'),
  ].map((item, index) => index === 4 ? { ...item, orgId: 'other-org' } : item), 'org');
  assert.deepEqual(shown.map(item => item.clientId), ['claude']);
});
