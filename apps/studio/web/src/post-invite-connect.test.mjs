import test from 'node:test';
import assert from 'node:assert/strict';
import { activeAgentConnections } from './agent-connection-list.mjs';
import {
  buildConnectPrompt,
  clearPendingInviteConnect,
  hasPendingInviteConnect,
  isAgentOrSlackConnected,
  markInviteAccepted,
  resolveConnectGuideUrl,
  shouldShowPostInviteModal,
  shouldShowSidebarConnect,
  slackConnectLine,
  slackConnectParts,
  slackLinkHint,
} from './post-invite-connect.mjs';

function memoryStorage() {
  const map = new Map();
  return {
    getItem: key => map.get(key) ?? null,
    setItem: (key, value) => map.set(key, String(value)),
    removeItem: key => map.delete(key),
  };
}

const conn = (clientId, status = 'connected', orgId = 'org-1') => ({
  id: `${clientId}-${status}`,
  clientId,
  status,
  orgId,
});

test('activeAgentConnections ignores Studio-held, revoked, expired, and other-org connections', () => {
  const list = [
    conn('slack', 'connected'),
    conn('incident-handoff', 'connected'),
    conn('claude', 'revoked'),
    conn('codex', 'expired'),
    conn('cursor', 'connected', 'org-2'),
    conn('claude', 'pending'),
    conn('cursor', 'connected'),
  ];
  assert.deepEqual(
    activeAgentConnections(list, 'org-1').map(c => c.id),
    ['claude-pending', 'cursor-connected'],
  );
});

test('post-invite modal shows once only when invited, unconnected, unlinked, and not browser-only', () => {
  const base = {
    pendingInvite: true,
    mcpUrl: 'https://acme.tryhamster.dev/mcp',
    connections: [conn('incident-handoff', 'connected'), conn('claude', 'expired')],
    orgId: 'org-1',
    slack: { installed: true, linked: false },
    browserOnlyOrgIds: [],
  };
  assert.equal(shouldShowPostInviteModal(base), true);
  assert.equal(shouldShowSidebarConnect(base), true);

  // Not from an invite: modal stays closed, sidebar affordance still shows.
  assert.equal(shouldShowPostInviteModal({ ...base, pendingInvite: false }), false);
  assert.equal(shouldShowSidebarConnect({ ...base, pendingInvite: false }), true);

  // Linked Slack hides both.
  assert.equal(shouldShowPostInviteModal({ ...base, slack: { installed: true, linked: true } }), false);
  assert.equal(shouldShowSidebarConnect({ ...base, slack: { installed: true, linked: true } }), false);

  // Connected agent hides both.
  assert.equal(isAgentOrSlackConnected({ connections: [conn('claude', 'connected')], orgId: 'org-1', slack: null }), true);
  assert.equal(shouldShowSidebarConnect({ ...base, connections: [conn('claude', 'connected')] }), false);

  // Browser-only hides both for that org, not another org.
  assert.equal(shouldShowPostInviteModal({ ...base, browserOnlyOrgIds: ['org-1'] }), false);
  assert.equal(shouldShowSidebarConnect({ ...base, browserOnlyOrgIds: ['org-1'] }), false);
  assert.equal(shouldShowSidebarConnect({ ...base, browserOnlyOrgIds: ['org-2'] }), true);
});

test('sessionStorage flag round-trips cleanly', () => {
  const storage = memoryStorage();
  assert.equal(hasPendingInviteConnect(storage), false);
  markInviteAccepted(storage);
  assert.equal(hasPendingInviteConnect(storage), true);
  clearPendingInviteConnect(storage);
  assert.equal(hasPendingInviteConnect(storage), false);
});

test('slackLinkHint uses the server appName and falls back to Hamster', () => {
  assert.equal(
    slackLinkHint('Hamster Acme'),
    'In Slack, send /hamster updates to Hamster Acme and open the link it sends',
  );
  assert.equal(
    slackLinkHint(null),
    'In Slack, send /hamster updates to Hamster and open the link it sends',
  );
});

test('resolveConnectGuideUrl prefers server connectGuideUrl and falls back to mcpUrl origin', () => {
  assert.equal(
    resolveConnectGuideUrl({
      connectGuideUrl: 'https://acme.tryhamster.dev/connect.md',
      mcpUrl: 'https://other.tryhamster.dev/mcp',
    }),
    'https://acme.tryhamster.dev/connect.md',
  );
  assert.equal(
    resolveConnectGuideUrl({
      connectGuideUrl: null,
      mcpUrl: 'https://acme.tryhamster.dev/mcp/',
    }),
    'https://acme.tryhamster.dev/connect.md',
  );
});

test('buildConnectPrompt produces the universal 1-prompt copy with or without orgName', () => {
  assert.equal(
    buildConnectPrompt({
      connectGuideUrl: 'https://acme.tryhamster.dev/connect.md',
      mcpUrl: 'https://acme.tryhamster.dev/mcp',
      orgName: 'Acme Engineering',
    }),
    'Read https://acme.tryhamster.dev/connect.md and connect me to Acme Engineering on Hamster.',
  );
  assert.equal(
    buildConnectPrompt({
      connectGuideUrl: null,
      mcpUrl: 'http://localhost:17310/mcp',
      orgName: '',
    }),
    'Read http://localhost:17310/connect.md and connect me to Hamster.',
  );
});

test('slackConnectLine avoids duplicate Slack suffix and falls back cleanly', () => {
  assert.equal(
    slackConnectLine({ appName: 'Hamster Acme', workspaceName: 'Acme' }),
    'Or use Hamster Acme in Acme Slack — send /hamster updates and open the link it sends',
  );
  assert.equal(
    slackConnectLine({ appName: 'Hamster Acme', workspaceName: 'Acme Slack' }),
    'Or use Hamster Acme in Acme Slack — send /hamster updates and open the link it sends',
  );
  assert.equal(
    slackConnectLine({ appName: null, workspaceName: null }),
    'Or use Hamster in Slack — send /hamster updates and open the link it sends',
  );
  assert.deepEqual(
    slackConnectParts({ appName: 'Hamster Localhost', workspaceName: 'Acme' }),
    {
      prefix: 'Or use Hamster Localhost in Acme Slack — send ',
      command: '/hamster updates',
      suffix: ' and open the link it sends',
    },
  );
});
