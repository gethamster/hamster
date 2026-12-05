import test from 'node:test';
import assert from 'node:assert/strict';
import { activeAgentConnections } from './agent-connection-list.mjs';
import {
  clearPendingInviteConnect,
  hasPendingInviteConnect,
  isAgentOrSlackConnected,
  markInviteAccepted,
  shouldShowPostInviteModal,
  shouldShowSidebarConnect,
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
