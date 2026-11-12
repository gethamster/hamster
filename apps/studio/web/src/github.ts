import { request } from './api';

export type GitHubNextStep = { action: string; userCode?: string; verificationUri?: string; codeExpiresAt?: string };
export type GitHubWaitingAuthorization = { organizationId: string; githubNextStep: GitHubNextStep; githubNextStepAdvice: string };
/** `unusable`: why GitHub cannot be connected from this Studio: an App whose shared callback can never return here, for an operator to fix, or a sandbox access that can't say which App it holds yet. `relinkToMint`: not linked where the App's key is held, so nothing they added is minted. `relinkToList`: linked before Studio recorded what they can push to, so nothing is listed for them to choose. */
export type GitHubAccountData = { configured: boolean; unusable?: string | null; githubWaitingAuthorizations?: GitHubWaitingAuthorization[]; account: { login: string; linkedAt: string; relinkToMint?: boolean; relinkToList?: boolean } | null };
export type GitHubInstallation = { id: number; account: string; accountType: string };
export type GitHubRepository = { installationId: number; id: number; fullName: string; defaultBranch: string; private?: boolean };
/** Why a selected repository gets no token yet: its installation is not connected where the App's key is held or is gone from GitHub, or its binder has not linked GitHub there. */
export type GitHubWaiting = 'installation_not_connected' | 'installation_gone' | 'binder_gone' | 'binder_not_linked' | 'binder_must_reconnect';
export type GitHubProjectRepository = GitHubRepository & { projectId: string; baseBranch: string; binder?: string | null; waiting?: GitHubWaiting | null; nextStep?: GitHubNextStep | null; nextStepAdvice?: string | null };
export type GitHubOrganizationData = {
  configured: boolean;
  unusable?: string | null;
  appSlug: string | null;
  installUrl: string | null;
  installations: GitHubInstallation[];
  repositories: GitHubRepository[];
  repositoriesUnavailable: boolean;
  /** The signed-in manager lists only what their own GitHub account reaches, so they connect it first. */
  linkToListRepositories: boolean;
  githubWaitingAuthorizations?: GitHubWaitingAuthorization[];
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

/** Callback parameters: an installation or account connection (`githubConnected`, `githubConnectionError`, `githubScope`) and an App created from a manifest (`githubApp`, `githubAppError`). */
const callbackParams = ['githubConnected', 'githubConnectionError', 'githubScope', 'githubApp', 'githubAppError'];

/** The callback's result, read once and removed from the address bar. */
export function takeGitHubCallbackResult(): { connected: boolean; error: string | null; organization: boolean; appCreated: boolean; appError: string | null } | null {
  if (!gitHubCallbackPending()) return null;
  const params = new URLSearchParams(window.location.search);
  const result = {
    connected: params.has('githubConnected'), error: params.get('githubConnectionError'), organization: params.get('githubScope') === 'organization',
    appCreated: params.get('githubApp') === 'created', appError: params.get('githubAppError'),
  };
  callbackParams.forEach(name => params.delete(name));
  const query = params.toString();
  window.history.replaceState(null, '', `${window.location.pathname}${query ? `?${query}` : ''}${window.location.hash}`);
  return result;
}

/** The settings page a pending callback returns to. */
export const gitHubCallbackPage = (): 'github' | 'integrations' => {
  const params = new URLSearchParams(window.location.search);
  return params.get('githubScope') === 'organization' || params.has('githubApp') || params.has('githubAppError') ? 'integrations' : 'github';
};

export const gitHubCallbackPending = () => {
  const params = new URLSearchParams(window.location.search);
  return callbackParams.some(name => name !== 'githubScope' && params.has(name));
};

export const gitHubErrorMessage = (code: string | null) => ({
  forbidden: 'Your GitHub account has no write access to a repository in that installation, or you can’t manage this organization. Check your access on GitHub, then connect again.',
  expired: 'That GitHub connection attempt expired. Start again.',
  conflict: 'That GitHub connection conflicts with an existing one.',
  'not-installed': 'Your GitHub account needs write access to a repository the App is installed on. Install it where you can push, or get write access to one of its repositories, then connect. If you asked an organization owner to install it, connect again once they approve.',
}[code ?? ''] ?? 'Connecting GitHub failed. Try again.');

/** The GitHub App this Studio uses. `available`: this Studio can take its own App; when false, it offers no change. `own`: the tenant's own App is in use, or the platform App (false); null where this Studio cannot tell. `connected`: the installations connected and the members linked; the App changes only while both are zero. */
export type GitHubAppData = { available: boolean; app: { slug: string; own: boolean | null } | null; callbackUrl: string; connected: { installations: number; members: number } };
export type GitHubAppCredentials = { appId: number; clientId: string; slug: string; privateKey: string; clientSecret: string };

const gitHubApp = '/api/v1/admin/github/app';
export const loadGitHubApp = (signal?: AbortSignal) => request<GitHubAppData>(gitHubApp, { signal });
export const saveOwnGitHubApp = (credentials: GitHubAppCredentials) => request<GitHubAppData>(gitHubApp, { method: 'PUT', body: JSON.stringify(credentials) });
export const returnToHamsterGitHubApp = () => request<GitHubAppData>(gitHubApp, { method: 'DELETE' });
/** `remains`: why something is still connected, in the server's words; null when nothing is. */
export const disconnectGitHubForEveryone = () => request<GitHubAppData & { remains: string | null }>(`${gitHubApp}/disconnect`, { method: 'POST' });

/** Sends the browser to GitHub with the App manifest; GitHub returns it to Studio when the App is created. */
export async function createGitHubApp(organization: string | null) {
  const { url, manifest } = await request<{ url: string; manifest: string }>(`${gitHubApp}/manifest`, { method: 'POST', body: JSON.stringify({ organization }) });
  const form = Object.assign(document.createElement('form'), { method: 'post', action: url });
  form.append(Object.assign(document.createElement('input'), { type: 'hidden', name: 'manifest', value: manifest }));
  document.body.append(form);
  form.submit();
}

/** What happened to the App setup after GitHub returned, by the code Studio landed on. `expired` and `refused` changed nothing. `connected`: someone connected GitHub meanwhile, and almost always GitHub made no App, because it makes one only when the code is exchanged. Any other code: Studio cannot tell which App is in use, so the message never says to delete one. */
export const gitHubAppErrorMessage = (code: string) => ({
  expired: 'That App setup expired. To start again, select Create your own App.',
  refused: 'GitHub did not accept the new App. The App in use did not change. To start again, select Create your own App.',
  connected: 'GitHub was connected while you created the App, so the App in use did not change. Disconnect GitHub for everyone, then select Create your own App again.',
}[code] ?? 'Studio could not confirm the App setup. Reload this page to see which App is in use.');
