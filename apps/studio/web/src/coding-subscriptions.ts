import { request } from './api';

export type CodingProvider = 'claude' | 'codex';
export type CodingSubscription = { connected: boolean; savedAt: string | null };
export type CodingSubscriptionsData =
  | { configured: false }
  | { configured: true; claude: CodingSubscription; codex: CodingSubscription };
const base = '/api/v1/coding-subscriptions';

export const loadCodingSubscriptions = (signal?: AbortSignal) => request<CodingSubscriptionsData>(base, { signal });
export const saveClaudeSubscription = (token: string) => request<void>(`${base}/claude`, { method: 'PUT', body: JSON.stringify({ token }) });
export const saveCodexSignIn = (authJson: string) => request<void>(`${base}/codex`, { method: 'PUT', body: JSON.stringify({ authJson }) });
export const removeCodingSubscription = (provider: CodingProvider) => request<void>(`${base}/${provider}`, { method: 'DELETE' });
