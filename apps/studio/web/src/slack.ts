import { request } from './api';

/** An organization's own Slack app. Studio never sends the token or signing secret back. */
export type SlackInstall = { slackTeamId: string | null; botUserId: string | null; verifiedAt: string | null; connectedAt: string };
/** `available`: whether this instance can store credentials. `requestUrl` and `manifest` are what the admin pastes into Slack. */
export type SlackSettings = { available: boolean; requestUrl: string; manifest: unknown; install: SlackInstall | null };

const path = (org: string) => `/api/v1/admin/organizations/${org}/slack`;
export const loadSlack = (org: string, signal?: AbortSignal) => request<SlackSettings>(path(org), { signal });
export const saveSlack = (org: string, botToken: string, signingSecret: string) =>
  request<SlackSettings>(path(org), { method: 'PUT', body: JSON.stringify({ botToken, signingSecret }) });
export const removeSlack = (org: string) => request<void>(path(org), { method: 'DELETE' });
