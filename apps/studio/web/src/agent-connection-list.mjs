// Studio holds these for the member. They are not MCP clients, so Settings > Agents does not list them.
const STUDIO_HELD_CLIENTS = ['slack', 'incident-handoff', 'studio-web', 'webhook'];

/** @param {string} clientId @returns {boolean} */
export function isStudioHeldConnection(clientId) {
  return STUDIO_HELD_CLIENTS.includes(clientId);
}

/** Connections the Agents page shows: this organization, still live, and not Studio-held.
 * @param {import('./agent-connections').AgentConnection[] | null | undefined} connections
 * @param {string} orgId
 * @returns {import('./agent-connections').AgentConnection[]} */
export function shownAgentConnections(connections, orgId) {
  return (connections ?? []).filter(connection => connection.orgId === orgId && connection.status !== 'revoked' && !isStudioHeldConnection(connection.clientId));
}

/** Unrevoked, unexpired AI agent connections for this organization (excluding Studio-held clients).
 * @param {import('./agent-connections').AgentConnection[] | null | undefined} connections
 * @param {string} orgId
 * @returns {import('./agent-connections').AgentConnection[]} */
export function activeAgentConnections(connections, orgId) {
  return shownAgentConnections(connections, orgId).filter(connection => connection.status !== 'expired');
}
