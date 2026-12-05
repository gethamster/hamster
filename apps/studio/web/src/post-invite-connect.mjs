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

/** Single-line Slack linking instruction matching Settings and the accepted one-time-link flow. */
export function slackLinkHint(appName) {
  const name = (appName || '').trim() || PRODUCT_NAME;
  return `In Slack, send /hamster updates to ${name} and open the link it sends`;
}
