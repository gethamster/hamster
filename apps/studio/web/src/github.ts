import { request } from './api';

export type GitHubAccountData = { configured: boolean; account: { login: string; linkedAt: string } | null };
export type GitHubInstallation = { id: number; account: string; accountType: string };
export type GitHubRepository = { installationId: number; id: number; fullName: string; defaultBranch: string; private?: boolean };
export type GitHubProjectRepository = GitHubRepository & { projectId: string; baseBranch: string };
export type GitHubOrganizationData = {
  configured: boolean;
  appSlug: string | null;
  installUrl: string | null;
  installations: GitHubInstallation[];
  repositories: GitHubRepository[];
  repositoriesUnavailable: boolean;
  projectRepositories: GitHubProjectRepository[];
  projects: { id: string; name: string }[];
};

const admin = (org: string) => `/api/v1/admin/organizations/${org}`;

export const loadGitHubAccount = (signal?: AbortSignal) => request<GitHubAccountData>('/api/v1/github/account', { signal });
export const linkGitHubAccount = () => request<{ redirectUrl: string }>('/api/v1/github/account/link', { method: 'POST' });
export const unlinkGitHubAccount = () => request<void>('/api/v1/github/account', { method: 'DELETE' });
export const loadGitHubOrganization = (org: string, signal?: AbortSignal) => request<GitHubOrganizationData>(`${admin(org)}/github`, { signal });
export const connectGitHubInstallations = (org: string) => request<{ redirectUrl: string }>(`${admin(org)}/github/installations`, { method: 'POST' });
export const disconnectGitHubInstallation = (org: string, installation: number) => request<void>(`${admin(org)}/github/installations/${installation}`, { method: 'DELETE' });
export const selectProjectRepositories = (org: string, project: string, repositories: { installationId: number; repositoryId: number; baseBranch?: string }[]) =>
  request<{ projectId: string; repositories: string[] }>(`${admin(org)}/projects/${project}/repositories`, { method: 'PUT', body: JSON.stringify({ repositories }) });

/** The callback's result, read once and removed from the address bar. */
export function takeGitHubCallbackResult(): { connected: boolean; error: string | null; organization: boolean } | null {
  const params = new URLSearchParams(window.location.search);
  if (!params.has('githubConnected') && !params.has('githubConnectionError')) return null;
  const result = { connected: params.has('githubConnected'), error: params.get('githubConnectionError'), organization: params.get('githubScope') === 'organization' };
  params.delete('githubConnected'); params.delete('githubConnectionError'); params.delete('githubScope');
  const query = params.toString();
  window.history.replaceState(null, '', `${window.location.pathname}${query ? `?${query}` : ''}${window.location.hash}`);
  return result;
}

/** The settings page a pending callback returns to. */
export const gitHubCallbackPage = (): 'github' | 'integrations' =>
  new URLSearchParams(window.location.search).get('githubScope') === 'organization' ? 'integrations' : 'github';

export const gitHubCallbackPending = () => {
  const params = new URLSearchParams(window.location.search);
  return params.has('githubConnected') || params.has('githubConnectionError');
};

export const gitHubErrorMessage = (code: string | null) => ({
  forbidden: 'Your GitHub account can’t access that installation, or you can’t manage this organization. Check your access on GitHub, then try again.',
  expired: 'That GitHub connection attempt expired. Start again.',
  conflict: 'That GitHub connection conflicts with an existing one.',
  'not-installed': 'Your GitHub account can’t access any installation of the App yet. Install it on GitHub first, then connect.',
}[code ?? ''] ?? 'Connecting GitHub failed. Try again.');
