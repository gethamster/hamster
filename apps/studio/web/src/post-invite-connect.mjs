import { activeAgentConnections } from './agent-connection-list.mjs';
import { PRODUCT_NAME } from './product-name.mjs';

export const POST_INVITE_CONNECT_KEY = 'studio:post-invite-connect';

export function markInviteAccepted(storage) {
  try { storage?.setItem(POST_INVITE_CONNECT_KEY, '1'); } catch { /* ignore storage errors */ }
}

export function hasPendingInviteConnect(storage) {
  try { return storage?.getItem(POST_INVITE_CONNECT_KEY) === '1'; } catch { return false; }
}

export function clearPendingInviteConnect(storage) {
  try { storage?.removeItem(POST_INVITE_CONNECT_KEY); } catch { /* ignore storage errors */ }
}

/** True when the member has at least one active (unrevoked, unexpired, non-Studio-held) AI agent
 * connection for `orgId`, or has linked Slack in `orgId`. */
export function isAgentOrSlackConnected({ connections, orgId, slack }) {
  if (!orgId) return false;
  return activeAgentConnections(connections, orgId).length > 0 || Boolean(slack?.linked);
}

/** True when the compact sidebar "Connect your agent" affordance should appear for `orgId`. */
export function shouldShowSidebarConnect({ mcpUrl, connections, orgId, slack, browserOnlyOrgIds }) {
  if (!mcpUrl || !orgId) return false;
  if ((browserOnlyOrgIds ?? []).includes(orgId)) return false;
  return !isAgentOrSlackConnected({ connections, orgId, slack });
}

/** True when the post-invite modal should auto-open right after accepting an invite. */
export function shouldShowPostInviteModal({ pendingInvite, mcpUrl, connections, orgId, slack, browserOnlyOrgIds }) {
  if (!pendingInvite) return false;
  return shouldShowSidebarConnect({ mcpUrl, connections, orgId, slack, browserOnlyOrgIds });
}

/** Universal 1-prompt copy for connecting any coding agent or web chat client.
 * Deliberately omits the organization name so untrusted org names cannot inject into the clipboard prompt. */
export function buildConnectPrompt({ connectGuideUrl }) {
  const guideUrl = (connectGuideUrl || '').trim();
  if (!guideUrl) return '';
  return `Follow the instructions at ${guideUrl} to connect to ${PRODUCT_NAME}.`;
}

/** Structured parts of the quiet 1-line Slack linking copy so `/hamster updates` renders as an inline copy pill. */
export function slackConnectParts({ appName, workspaceName }) {
  const app = (appName || '').trim() || PRODUCT_NAME;
  const workspace = (workspaceName || '').trim();
  const target = workspace
    ? (/\bslack$/i.test(workspace) ? workspace : `${workspace} Slack`)
    : 'Slack';
  return {
    prefix: `Or use ${app} in ${target} — send `,
    command: '/hamster updates',
    suffix: ' and open the link it sends',
  };
}
