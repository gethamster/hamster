import { request } from './api';

/** Chat apps (Slack first): the parts every provider shares. */
export type ChatProvider = 'slack';

/** An organization's own app for one provider. Studio never sends its credentials back. */
export type ChatInstall = { workspaceId: string | null; workspaceName: string | null; linkedPeople: number; appUserId: string | null; projectId: string | null; verifiedAt: string | null; connectedAt: string };
/**
 * `available`: whether this instance can store credentials. `requestUrl` is where the provider sends events;
 * `setup` is what the provider's setup page shows (Slack: `{ manifest }`).
 */
export type ChatSettings<Setup = unknown> = { provider: ChatProvider; available: boolean; requestUrl: string; setup: Setup; install: ChatInstall | null };

const settingsPath = (org: string, provider: ChatProvider) => `/api/v1/admin/organizations/${org}/chat/${provider}`;
export const loadChat = <Setup,>(org: string, provider: ChatProvider, signal?: AbortSignal) =>
  request<ChatSettings<Setup>>(settingsPath(org, provider), { signal });
/** `credentials` is the provider's own form (Slack: `{ botToken, signingSecret }`); Studio proves them with the provider before saving. */
export const connectChat = <Setup,>(org: string, provider: ChatProvider, credentials: Record<string, string>) =>
  request<ChatSettings<Setup>>(settingsPath(org, provider), { method: 'PUT', body: JSON.stringify(credentials) });
export const disconnectChat = (org: string, provider: ChatProvider) => request<void>(settingsPath(org, provider), { method: 'DELETE' });
/** The project asks from this provider's app run in. */
export const chooseChatProject = <Setup,>(org: string, provider: ChatProvider, projectId: string) =>
  request<ChatSettings<Setup>>(`${settingsPath(org, provider)}/project`, { method: 'PUT', body: JSON.stringify({ projectId }) });

/** A one-time link offer a chat app sent a person, as the signed-in member sees it. */
export type ChatLinkOffer = { provider: string; externalUserId: string; workspaceId: string | null; projectName: string };
const linkPath = (token: string) => `/api/v1/chat/links/${encodeURIComponent(token)}`;
export const loadChatLink = (token: string, signal?: AbortSignal) => request<ChatLinkOffer>(linkPath(token), { signal });
export const confirmChatLink = (token: string) => request<{ linked: boolean }>(linkPath(token), { method: 'POST' });
