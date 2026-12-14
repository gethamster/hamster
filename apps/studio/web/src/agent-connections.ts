import { post, request } from './api';
import type { NotificationLevelInfo } from './NotificationLevel';

export type AgentProvider = 'claude' | 'openai' | 'grok' | 'other';
export type AgentConnection = {
  id: string;
  clientId: string;
  label: string;
  orgId: string;
  projectId: string;
  projectName: string;
  /** The further projects this connection covers, beside its first project. */
  alsoProjects: { id: string; name: string }[];
  createdAt: string;
  expiresAt: string;
  lastUsedAt: string | null;
  status: 'pending' | 'connected' | 'expired' | 'revoked';
  /** `all`, `balanced`, or `none`. A missing row is all, the reach before profiles. */
  profile?: 'all' | 'balanced' | 'none';
};
export type AgentConnectionsData = {
  connections: AgentConnection[];
  mcpUrl: string | null;
  /** Public unauthenticated markdown connect guide URL (`<origin>/connect.md`). */
  connectGuideUrl?: string | null;
  /** Organization IDs where this member chose "Browser only" to hide the sidebar connect prompt. */
  browserOnlyOrgIds?: string[];
  oauthClients: { clientId: string; name: string; provider: AgentProvider }[];
  /** All, Balanced and None with what each sends: the server's one definition. Absent from an older server. */
  levels?: NotificationLevelInfo[];
};
export type AgentAccess = { connection: AgentConnection; token: string };
const base = '/api/v1/agent-connections';

export const loadAgentConnections = (signal?: AbortSignal) => request<AgentConnectionsData>(base, { signal });
export const saveBrowserOnlyChoice = (orgId: string, browserOnly: boolean) =>
  request<{ orgId: string; browserOnly: boolean }>(`${base}/browser-only`, {
    method: 'PUT',
    body: JSON.stringify({ orgId, browserOnly }),
  });
export const createAgentAccess = (projectId: string, alsoProjectIds: string[], clientId: AgentProvider, label: string) => post<AgentAccess>(base, { projectId, alsoProjectIds, clientId, label });
export const setAgentConnectionProjects = (id: string, alsoProjectIds: string[]) =>
  request<{ connection: AgentConnection }>(`${base}/${encodeURIComponent(id)}/projects`, { method: 'PUT', body: JSON.stringify({ alsoProjectIds }) });
export const renameAgentConnection = (id: string, label: string) =>
  request<{ connection: AgentConnection }>(`${base}/${encodeURIComponent(id)}`, { method: 'PATCH', body: JSON.stringify({ label }) });
export const reconnectAgentAccess = (id: string) => post<AgentAccess>(`${base}/${encodeURIComponent(id)}/reconnect`, {});
export const revokeAgentAccess = (id: string) => request<void>(`${base}/${encodeURIComponent(id)}`, { method: 'DELETE' });

export type WebhookEvent = 'thread.updated' | 'discovery.updated' | 'decision.requested' | 'message.updated' | 'thread.activity';
export type AgentWebhook = { host: string; authorization: boolean; events: WebhookEvent[]; batch?: boolean; lastDeliveryAt?: string | null; lastDeliveryError?: string | null };
export type AgentWebhookResponse = {
  webhook: AgentWebhook | null;
  label?: string | null;
  standalone?: boolean;
  profile?: 'all' | 'balanced' | 'none';
};
export type StandaloneWebhook = {
  connectionId: string;
  label: string;
  standalone: boolean;
  host: string;
  authorization: boolean;
  events: WebhookEvent[];
  batch: boolean;
  profile: 'all' | 'balanced' | 'none';
  lastDeliveryAt?: string | null;
  lastDeliveryError?: string | null;
};
export type WebhookTestResult = {
  connectionId: string;
  kind: 'webhook';
  host: string;
  delivered: boolean;
  error?: string | null;
};
const webhookPath = (id: string) => `${base}/${encodeURIComponent(id)}/webhook`;
export const loadAgentWebhook = (id: string, signal?: AbortSignal) => request<AgentWebhookResponse>(webhookPath(id), { signal });
export const saveAgentWebhook = (
  id: string,
  input: { url?: string; authorization?: string; clearAuthorization?: boolean; label?: string; events: WebhookEvent[]; batch?: boolean },
) =>
  request<AgentWebhookResponse>(webhookPath(id), {
    method: 'PUT',
    body: JSON.stringify({
      ...(input.url !== undefined ? { url: input.url || null } : {}),
      ...(input.authorization !== undefined ? { authorization: input.authorization || null } : {}),
      ...(input.clearAuthorization ? { clearAuthorization: true } : {}),
      ...(input.label !== undefined ? { label: input.label } : {}),
      events: input.events,
      ...(input.batch !== undefined ? { batch: input.batch } : {}),
    }),
  });
export const removeAgentWebhook = (id: string) => request<void>(webhookPath(id), { method: 'DELETE' });
export const testAgentWebhook = (id: string) => post<WebhookTestResult>(`${webhookPath(id)}/test`, {});
export const createStandaloneWebhook = (
  orgId: string,
  input: { label?: string; url: string; authorization?: string; events?: WebhookEvent[]; batch?: boolean; projectIds?: string[] },
) =>
  post<StandaloneWebhook>(`/api/v1/organizations/${encodeURIComponent(orgId)}/webhooks`, {
    label: input.label?.trim() || undefined,
    url: input.url,
    authorization: input.authorization?.trim() || undefined,
    events: input.events,
    batch: input.batch,
    projectIds: input.projectIds,
  });

export type UpdatesDestination = {
  kind: 'webhook' | 'slack' | 'agent';
  connectionId?: string;
  label?: string;
  standalone?: boolean;
  host?: string;
  events?: WebhookEvent[];
  profile?: 'all' | 'balanced' | 'none';
  lastDeliveryAt?: string | null;
  lastDeliveryError?: string | null;
  failing?: boolean;
  pending?: 'link' | 'starting';
};
export type UpdatesState = {
  setUp: boolean;
  declined: boolean;
  destinations: UpdatesDestination[];
  lastDeliveredAt: string | null;
  slack: { workspace: string; linked: boolean; chosen: boolean } | null;
};
export type UpdatesTest = { tests: { kind: 'webhook' | 'slack'; host?: string; delivered: boolean }[]; summary: string };
const updatesPath = (orgId: string) => `/api/v1/organizations/${encodeURIComponent(orgId)}/updates`;
export const loadUpdates = (orgId: string, signal?: AbortSignal) => request<UpdatesState>(updatesPath(orgId), { signal });
export const sendUpdatesTest = (orgId: string) => post<UpdatesTest>(`${updatesPath(orgId)}/tests`, {});
export const saveNotificationProfile = (orgId: string, target: string, profile: 'all' | 'balanced' | 'none') =>
  request<UpdatesState>(`${updatesPath(orgId)}/profiles`, { method: 'PUT', body: JSON.stringify({ target, profile }) });
