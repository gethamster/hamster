import { request } from './api';

/** Chat apps (Slack first): the parts every provider shares. */
export type ChatProvider = 'slack';

/** An organization's own app for one provider. Studio never sends its credentials back. */
export type ChatInstall = { appId?: string | null; workspaceId: string | null; workspaceName: string | null; linkedPeople: number; tokenRefused?: boolean; reinstallUrl?: string; verifyUrl: string | null; updateAvailable: boolean; appVersion: number; manifestVersion: number; updateNotes: string[]; appUserId: string | null; directMessages: boolean; verifiedAt: string | null; connectedAt: string };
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

/** Minutes the bot stays quiet in a channel after an unprompted post, 0 to 1440 (0 is off). Mentions and direct messages still get answers. */
export const saveChatCooldown = (org: string, cooldownMinutes: number) =>
  request<{ cooldownMinutes: number }>(`/api/v1/admin/organizations/${org}/chat/decisions/cooldown`, { method: 'PUT', body: JSON.stringify({ cooldownMinutes }) });

export type ProjectThreadListMode = 'default' | 'channel' | 'off';
export type ProjectThreadListChannel = {
  projectId: string;
  mode: ProjectThreadListMode;
  channel: string | null;
  problem?: string;
  unlinked?: number;
};

/** The private channel used as the thread list, and the private channels the app is in. */
export type ChatThreadList = {
  channel: string | null;
  options: { id: string; name: string }[];
  /** Why Slack did not answer, in plain words. Shown once for the whole Channel routing card. */
  optionsError?: string;
  /** Slack refused the install's bot token on this read; Settings reloads the install row. */
  tokenRefused?: boolean;
  /** What fixes `optionsError`: update the app Hamster made, add the permission in the app's Slack settings, or read the channels again. */
  optionsAction?: 'update' | 'permissions' | 'refresh';
  /** Why the list cannot post in the selected channel. */
  problem?: string;
  /** People in the channel with no Hamster link. Bots are not counted. */
  unlinked?: number;
  /** Optional per-project overrides (specific private channel or Off). */
  projectChannels?: ProjectThreadListChannel[];
  /** Alignment only: projects that cannot inherit the Default decisions channel. */
  restrictedProjects?: string[];
};
export const loadChatThreadList = (
  org: string,
  signal?: AbortSignal,
  options?: { refresh?: boolean },
) =>
  request<ChatThreadList>(
    `/api/v1/admin/organizations/${org}/chat/slack/thread-list${options?.refresh ? '?refresh=true' : ''}`,
    { signal },
  );
export const saveChatThreadList = (
  org: string,
  channel: string | null,
  projectChannels?: { projectId: string; mode: ProjectThreadListMode; channel: string | null }[],
) =>
  request<{ channel: string | null; projectChannels?: ProjectThreadListChannel[] }>(
    `/api/v1/admin/organizations/${org}/chat/slack/thread-list`,
    {
      method: 'PUT',
      body: JSON.stringify(
        projectChannels !== undefined ? { channel, projectChannels } : { channel },
      ),
    },
  );

/** The private channel used for team-wide decision proposals, and the private channels the app is in. */
export const loadChatAlignmentChannel = (
  org: string,
  signal?: AbortSignal,
  options?: { refresh?: boolean },
) =>
  request<ChatThreadList>(
    `/api/v1/admin/organizations/${org}/chat/slack/alignment-channel${options?.refresh ? '?refresh=true' : ''}`,
    { signal },
  );
export const saveChatAlignmentChannel = (
  org: string,
  channel: string | null,
  projectChannels?: { projectId: string; mode: ProjectThreadListMode; channel: string | null }[],
) =>
  request<{ channel: string | null; projectChannels?: ProjectThreadListChannel[] }>(
    `/api/v1/admin/organizations/${org}/chat/slack/alignment-channel`,
    {
      method: 'PUT',
      body: JSON.stringify(
        projectChannels !== undefined ? { channel, projectChannels } : { channel },
      ),
    },
  );

/** Studio makes the app with a one-time provider token (never stored); the admin then allows it at `authorizeUrl`. */
export const startChatApp = (org: string, provider: ChatProvider, providerToken: string) =>
  request<{ authorizeUrl: string }>(`${settingsPath(org, provider)}/app`, { method: 'PUT', body: JSON.stringify({ providerToken }) });
/** Saves this Studio's manifest to the app Studio made. `authorizeUrl` is set when the update added permissions to allow. */
export const updateChatApp = (org: string, provider: ChatProvider, providerToken: string) =>
  request<{ authorizeUrl: string | null }>(`${settingsPath(org, provider)}/app/update`, { method: 'PUT', body: JSON.stringify({ providerToken }) });
export const resumeChatApp = (org: string, provider: ChatProvider) =>
  request<{ authorizeUrl: string }>(`${settingsPath(org, provider)}/app/authorize`, { method: 'POST' });
export const cancelChatApp = <Setup,>(org: string, provider: ChatProvider) =>
  request<ChatSettings<Setup>>(`${settingsPath(org, provider)}/app`, { method: 'DELETE' });

/** A one-time link offer a chat app sent a person, as the signed-in member sees it. */
export type ChatLinkOffer = { provider: string; externalUserId: string; userName: string | null; workspaceId: string; workspaceName: string | null; projectName?: string | null };
// The token goes in the body, so request logs never hold it.
export const loadChatLink = (token: string, signal?: AbortSignal) =>
  request<ChatLinkOffer>('/api/v1/chat/links/lookup', { method: 'POST', body: JSON.stringify({ token }), signal });
export const confirmChatLink = (token: string) =>
  request<{ linked: boolean; resumed?: boolean }>('/api/v1/chat/links/confirm', { method: 'POST', body: JSON.stringify({ token }) });

/** The signed-in member's own Slack direct-message switch (Settings > Agents) and install metadata. */
export type SlackDirectMessages = {
  installed: boolean;
  linked: boolean;
  enabled: boolean;
  adminEnabled?: boolean;
  profile: 'all' | 'balanced' | 'none';
  workspaceName?: string | null;
  appName?: string | null;
  openInSlackUrl?: string | null;
};
const mineSlackPath = (org: string) => `/api/v1/organizations/${encodeURIComponent(org)}/chat/slack/direct-messages`;
export const loadSlackDirectMessages = (org: string, signal?: AbortSignal) => request<SlackDirectMessages>(mineSlackPath(org), { signal });
export const chooseSlackDirectMessages = (org: string, profile: 'all' | 'balanced' | 'none') =>
  request<SlackDirectMessages>(mineSlackPath(org), { method: 'PUT', body: JSON.stringify({ profile }) });

/** One Slack account linked to the signed-in member. `name` is null when Slack did not give it. */
export type SlackAccount = { id: string; userId: string; name: string | null; linkedAt: string };
const slackAccountsPath = (org: string) => `/api/v1/organizations/${encodeURIComponent(org)}/chat/slack/accounts`;
export const loadSlackAccounts = (org: string, signal?: AbortSignal) => request<SlackAccount[]>(slackAccountsPath(org), { signal });
/** Ends one of the member's links, or all of them, and returns what is still linked. */
export const disconnectSlackAccounts = (org: string, link?: string) =>
  request<SlackAccount[]>(link ? `${slackAccountsPath(org)}/${encodeURIComponent(link)}` : slackAccountsPath(org), { method: 'DELETE' });
