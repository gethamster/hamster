import { post, request } from './api';
import { discoverClientRegistration } from './agent-setup.mjs';

export type AgentProvider = 'claude' | 'openai' | 'grok' | 'other';
export type AgentConnection = {
  id: string;
  clientId: string;
  label: string;
  orgId: string;
  projectId: string;
  projectName: string;
  createdAt: string;
  expiresAt: string;
  lastUsedAt: string | null;
  status: 'pending' | 'connected' | 'expired' | 'revoked';
};
export type AgentConnectionsData = {
  connections: AgentConnection[];
  mcpUrl: string | null;
  oauthClients: { clientId: string; name: string; provider: AgentProvider }[];
  /** Agents may register themselves, so any MCP client with OAuth can sign in. Null when discovery failed. */
  clientRegistration: boolean | null;
};
export type AgentAccess = { connection: AgentConnection; token: string };
const base = '/api/v1/agent-connections';

export async function loadAgentConnections(signal?: AbortSignal): Promise<AgentConnectionsData> {
  const data = await request<Omit<AgentConnectionsData, 'clientRegistration'>>(base, { signal });
  if (!data.mcpUrl) return { ...data, clientRegistration: false };
  const clientRegistration = await discoverClientRegistration(() => request<{ registration_endpoint?: string }>('/.well-known/oauth-authorization-server', { signal }));
  return { ...data, clientRegistration };
}
export const createAgentAccess = (projectId: string, clientId: AgentProvider) => post<AgentAccess>(base, { projectId, clientId, label: 'MCP client' });
export const reconnectAgentAccess = (id: string) => post<AgentAccess>(`${base}/${encodeURIComponent(id)}/reconnect`, {});
export const revokeAgentAccess = (id: string) => request<void>(`${base}/${encodeURIComponent(id)}`, { method: 'DELETE' });
