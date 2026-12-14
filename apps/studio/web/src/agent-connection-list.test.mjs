import { spawnSync } from 'node:child_process';
import test from 'node:test';
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { shownAgentConnections } from './agent-connection-list.mjs';

const web = fileURLToPath(new URL('..', import.meta.url));

test('Settings > Agents type-checks', () => {
  const tsc = fileURLToPath(new URL('../node_modules/typescript/bin/tsc', import.meta.url));
  const result = spawnSync(process.execPath, [tsc, '--noEmit', '--pretty', 'false', '-p', web], { encoding: 'utf8' });
  assert.equal(result.status, 0, `${result.stdout}${result.stderr}`);
});

const row = (clientId, status = 'pending') => ({ id: clientId, orgId: 'org', clientId, status, label: clientId });

test('the agent list hides Slack, Studio Web, standalone webhooks, and the incident hand-off', () => {
  const shown = shownAgentConnections([
    row('claude', 'connected'),
    row('slack'),
    row('incident-handoff', 'connected'),
    row('studio-web', 'connected'),
    row('webhook', 'connected'),
    row('other', 'revoked'),
    row('grok', 'connected'),
  ].map((item, index) => index === 6 ? { ...item, orgId: 'other-org' } : item), 'org');
  assert.deepEqual(shown.map(item => item.clientId), ['claude']);
});
