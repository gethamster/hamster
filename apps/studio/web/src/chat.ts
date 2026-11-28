import { request } from './api';

/** Chat apps (Slack first): the parts every provider shares. */
export type ChatProvider = 'slack';

/** An organization's own app for one provider. Studio never sends its credentials back. */
export type ChatInstall = { workspaceId: string | null; workspaceName: string | null; linkedPeople: number; verifyUrl: string | null; updateAvailable: boolean; appVersion: number; manifestVersion: number; updateNotes: string[]; appUserId: string | null; projectId: string | null; directMessages: boolean; verifiedAt: string | null; connectedAt: string };
/**
 * `available`: whether this instance can store credentials. `requestUrl` is where the provider sends events;
 * `setup` is what the provider's setup page shows (Slack: `{ manifest }`). `cooldownMinutes` is the organization's
 * quiet time after an unprompted post (0 is off).
 */
export type ChatSettings<Setup = unknown> = { provider: ChatProvider; available: boolean; requestUrl: string; setup: Setup; install: ChatInstall | null; pending: ChatPending | null; cooldownMinutes: number };
/** An app Studio made in the provider that waits for an admin to allow it. `failure` says why the last try did not finish. */
export type ChatPending = { appId: string; failure: string | null; createdAt: string };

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

/** Whether the app sends each linked member the questions that wait for them in a direct message. */
export const chooseChatDirectMessages = <Setup,>(org: string, provider: ChatProvider, enabled: boolean) =>
  request<ChatSettings<Setup>>(`${settingsPath(org, provider)}/direct-messages`, { method: 'PUT', body: JSON.stringify({ enabled }) });

/** Minutes the bot stays quiet in a channel after an unprompted post, 0 to 1440 (0 is off). Mentions and direct messages still get answers. */
export const saveChatCooldown = (org: string, cooldownMinutes: number) =>
  request<{ cooldownMinutes: number }>(`/api/v1/admin/organizations/${org}/chat/decisions/cooldown`, { method: 'PUT', body: JSON.stringify({ cooldownMinutes }) });

/** The private channel used as the thread list, and the private channels the app is in. */
export type ChatThreadList = {
  channel: string | null;
  options: { id: string; name: string }[];
  optionsError?: string;
  /** Why the list cannot post in the selected channel. */
  problem?: string;
  /** People in the channel with no Studio link. Bots are not counted. */
  unlinked?: number;
};
export const loadChatThreadList = (org: string, signal?: AbortSignal) =>
  request<ChatThreadList>(`/api/v1/admin/organizations/${org}/chat/slack/thread-list`, { signal });
export const saveChatThreadList = (org: string, channel: string | null) =>
  request<{ channel: string | null }>(`/api/v1/admin/organizations/${org}/chat/slack/thread-list`, { method: 'PUT', body: JSON.stringify({ channel }) });

/** Studio makes the app with a one-time provider token (never stored); the admin then allows it at `authorizeUrl`. */
export const startChatApp = (org: string, provider: ChatProvider, providerToken: string, projectId?: string) =>
  request<{ authorizeUrl: string }>(`${settingsPath(org, provider)}/app`, { method: 'PUT', body: JSON.stringify({ providerToken, projectId }) });
/** Saves this Studio's manifest to the app Studio made. `authorizeUrl` is set when the update added permissions to allow. */
export const updateChatApp = (org: string, provider: ChatProvider, providerToken: string) =>
  request<{ authorizeUrl: string | null }>(`${settingsPath(org, provider)}/app/update`, { method: 'PUT', body: JSON.stringify({ providerToken }) });
export const resumeChatApp = (org: string, provider: ChatProvider) =>
  request<{ authorizeUrl: string }>(`${settingsPath(org, provider)}/app/authorize`, { method: 'POST' });
export const cancelChatApp = <Setup,>(org: string, provider: ChatProvider) =>
  request<ChatSettings<Setup>>(`${settingsPath(org, provider)}/app`, { method: 'DELETE' });

/** A one-time link offer a chat app sent a person, as the signed-in member sees it. */
export type ChatLinkOffer = { provider: string; externalUserId: string; userName: string | null; workspaceId: string; workspaceName: string | null; projectName: string };
// The token goes in the body, so request logs never hold it.
export const loadChatLink = (token: string, signal?: AbortSignal) =>
  request<ChatLinkOffer>('/api/v1/chat/links/lookup', { method: 'POST', body: JSON.stringify({ token }), signal });
export const confirmChatLink = (token: string) =>
  request<{ linked: boolean; resumed?: boolean }>('/api/v1/chat/links/confirm', { method: 'POST', body: JSON.stringify({ token }) });

/** One ambient decision the bot made, for an admin to review. `cite` is the knowledge item a note would link. */
export type ChatDecision = {
  id: string; createdAt: string; conversationId: string; threadId: string;
  outcome: 'vetoed' | 'decided' | 'failed'; shouldEngage: boolean; suggestedMode: string | null; posted: boolean;
  excerpt: string | null; failure: string | null; engageP: number | null;
  thresholds: { engage: number; reply: number } | null; reason: string | null; suppressedReason: string | null;
  cite: { id: string; title: string; standing: string; score: number } | null;
  candidates: { id: string; title: string; standing: string; score: number }[];
  post: { text?: string; failure?: string } | null;
  label: { label: string; note: string | null; labelledByName: string | null; labelledAt: string } | null;
};
export type ChatDecisionCursor = { beforeAt: string; beforeId: string };
/** Of posted decisions an admin labelled, `precision` is the share labelled helpful; `null` until one is labelled. */
export type ChatDecisionSummary = { posted: number; postedLabelled: number; helpful: number; precision: number | null; silent: number; silentLabelled: number; shouldHavePosted: number };
export type ChatDecisionPage = { decisions: ChatDecision[]; next: ChatDecisionCursor | null; summary: ChatDecisionSummary };

const decisionsPath = (org: string, provider: ChatProvider) => `${settingsPath(org, provider)}/decisions`;
/** `query` is a query string from `decisionQuery`. */
export const loadChatDecisions = (org: string, provider: ChatProvider, query: string, signal?: AbortSignal) =>
  request<ChatDecisionPage>(`${decisionsPath(org, provider)}${query}`, { signal });
export const labelChatDecision = (org: string, provider: ChatProvider, id: string, label: string, note: string) =>
  request<ChatDecision>(`${decisionsPath(org, provider)}/${id}/label`, { method: 'PUT', body: JSON.stringify({ label, note }) });
export const clearChatDecisionLabel = (org: string, provider: ChatProvider, id: string) =>
  request<ChatDecision>(`${decisionsPath(org, provider)}/${id}/label`, { method: 'DELETE' });

/** The signed-in member's own Slack direct-message switch (Settings > Agents). */
export type SlackDirectMessages = { installed: boolean; linked: boolean; enabled: boolean; adminEnabled: boolean; profile: 'all' | 'balanced' | 'none'; projectName?: string | null };
const mineSlackPath = (org: string) => `/api/v1/organizations/${encodeURIComponent(org)}/chat/slack/direct-messages`;
export const loadSlackDirectMessages = (org: string, signal?: AbortSignal) => request<SlackDirectMessages>(mineSlackPath(org), { signal });
export const chooseSlackDirectMessages = (org: string, profile: 'all' | 'balanced' | 'none') =>
  request<SlackDirectMessages>(mineSlackPath(org), { method: 'PUT', body: JSON.stringify({ profile }) });
