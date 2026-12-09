import { apiSession, request } from './api';
import { githubReturnHashKey } from './authorization-window.mjs';
import { PRODUCT_NAME } from './product-name.mjs';

export type GitHubNextStep = { action: string; codeExpiresAt?: string };
export type GitHubWaitingAuthorization = { organizationId: string; githubNextStep: GitHubNextStep; githubNextStepAdvice: string };
/** `unusable`: why GitHub cannot be connected from this Studio: an App whose shared callback can never return here, for an operator to fix, or a sandbox access that can't say which App it holds yet. `relinkToMint`: not linked where the App's key is held, so nothing they added is minted. `relinkToList`: linked before Studio recorded what they can push to, so nothing is listed for them to choose. */
export type GitHubAccountData = { configured: boolean; unusable?: string | null; githubWaitingAuthorizations?: GitHubWaitingAuthorization[]; account: { login: string; linkedAt: string; relinkToMint?: boolean; relinkToList?: boolean } | null };
/** `newRepositoryUrl`: GitHub's new-repository page for this account. */
export type GitHubInstallation = { id: number; account: string; accountType: string; newRepositoryUrl?: string | null };
export type GitHubRepository = { installationId: number; id: number; fullName: string; defaultBranch: string; private?: boolean };
export type GitHubRepositoryBranches = { branches: string[]; defaultBranch?: string; empty?: boolean };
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

/** Shared in-flight promises keyed by signed-in member + scope so simultaneous callers (e.g. SourceSettings and GitHubProject) never issue duplicate GitHub overview requests. */
const inFlightOverviews = new Map<string, Promise<GitHubOrganizationData>>();

export function clearInFlightGitHubOverviews() {
  inFlightOverviews.clear();
}

if (typeof window !== 'undefined') {
  window.addEventListener('studio-session-expired', clearInFlightGitHubOverviews);
  window.addEventListener('studio-session-ended', clearInFlightGitHubOverviews);
}

function abortError() {
  return new DOMException('Aborted', 'AbortError');
}

function withCallerSignal<T>(promise: Promise<T>, signal?: AbortSignal): Promise<T> {
  if (!signal) return promise;
  if (signal.aborted) return Promise.reject(abortError());
  return new Promise<T>((resolve, reject) => {
    const onAbort = () => reject(abortError());
    signal.addEventListener('abort', onAbort, { once: true });
    promise.then(
      value => { signal.removeEventListener('abort', onAbort); resolve(value); },
      error => { signal.removeEventListener('abort', onAbort); reject(error); },
    );
  });
}

function shareOverview(scope: string, url: string, signal?: AbortSignal, options?: { refresh?: boolean }): Promise<GitHubOrganizationData> {
  if (signal?.aborted) return Promise.reject(abortError());
  if (options?.refresh) {
    const key = `${apiSession()?.user.id ?? ''}:${scope}`;
    inFlightOverviews.delete(key);
    return request<GitHubOrganizationData>(`${url}?refresh=1`, { signal });
  }
  const key = `${apiSession()?.user.id ?? ''}:${scope}`;
  let shared = inFlightOverviews.get(key);
  if (!shared) {
    shared = request<GitHubOrganizationData>(url).finally(() => {
      if (inFlightOverviews.get(key) === shared) inFlightOverviews.delete(key);
    });
    inFlightOverviews.set(key, shared);
  }
  return withCallerSignal(shared, signal);
}

export const loadGitHubAccount = (signal?: AbortSignal) => request<GitHubAccountData>('/api/v1/github/account', { signal });
export const linkGitHubAccount = () => { clearInFlightGitHubOverviews(); return request<{ redirectUrl: string }>('/api/v1/github/account/link', { method: 'POST' }); };
export const unlinkGitHubAccount = () => { clearInFlightGitHubOverviews(); return request<void>('/api/v1/github/account', { method: 'DELETE' }); };
export const loadGitHubOrganization = (org: string, signal?: AbortSignal, options?: { refresh?: boolean }) =>
  shareOverview(`org:${org}`, `${admin(org)}/github`, signal, options);
/** What a member who manages one project's repositories may choose from, with only that project's selection. */
export const loadGitHubProject = (org: string, project: string, signal?: AbortSignal, options?: { refresh?: boolean }) =>
  shareOverview(`project:${org}:${project}`, `${admin(org)}/projects/${project}/github`, signal, options);
/** Whether Web Chief shows the GitHub card the moment a message is sent, before Chief's turn
 * (`github::source_hint`). Any other answer is no card. */
export async function loadChiefSourceHint(org: string, project: string, text: string): Promise<{ kind: 'github'; projectId: string; ourGitCreationAvailable?: boolean; openPicker?: boolean } | null> {
  const { card } = await request<{ card?: { kind?: unknown; projectId?: unknown; ourGitCreationAvailable?: unknown; openPicker?: unknown } | null }>(`${admin(org)}/projects/${project}/chief/source-hint`, { method: 'POST', body: JSON.stringify({ text }) });
  if (card?.kind !== 'github' || typeof card.projectId !== 'string' || !card.projectId) return null;
  return {
    kind: 'github',
    projectId: card.projectId,
    ...(typeof card.ourGitCreationAvailable === 'boolean' ? { ourGitCreationAvailable: card.ourGitCreationAvailable } : {}),
    ...(typeof card.openPicker === 'boolean' ? { openPicker: card.openPicker } : {}),
  };
}
/** Set while a connect this page started is out at GitHub, so the callback it returns by is known not to be an assistant's. */
const installationsStartedHereKey = 'studio.githubInstallationsStartedHere';
export async function connectGitHubInstallations(org: string) {
  clearInFlightGitHubOverviews();
  const started = await request<{ redirectUrl: string; connectUrl?: string; installUrl?: string }>(`${admin(org)}/github/installations`, { method: 'POST' });
  sessionStorage.setItem(installationsStartedHereKey, '1');
  return started;
}
/**
 * Where Connect GitHub sends the popup. With no installation connected yet, it starts with GitHub
 * authorization: that connects an app already installed at once, and otherwise the callback
 * continues to the install page. Once one is connected, Connect is for another account or for
 * sharing more repositories, which only GitHub's install and configure page offers.
 */
export function connectGitHubUrl(started: { redirectUrl: string; connectUrl?: string }, connectedInstallations: number) {
  return connectedInstallations === 0 ? started.redirectUrl : started.connectUrl ?? started.redirectUrl;
}
export const disconnectGitHubInstallation = (org: string, installation: number) => {
  clearInFlightGitHubOverviews();
  return request<void>(`${admin(org)}/github/installations/${installation}`, { method: 'DELETE' });
};
export const selectProjectRepositories = (org: string, project: string, repositories: { installationId: number; repositoryId: number; baseBranch?: string }[]) => {
  clearInFlightGitHubOverviews();
  return request<{ projectId: string; repositories: string[] }>(`${admin(org)}/projects/${project}/repositories`, { method: 'PUT', body: JSON.stringify({ repositories }) });
};
export const loadGitHubRepositoryBranches = (
  org: string,
  project: string,
  installationId: number,
  repositoryId: number,
  signal?: AbortSignal,
) => request<GitHubRepositoryBranches>(
  `${admin(org)}/projects/${project}/repositories/${installationId}/${repositoryId}/branches`,
  { signal },
);

/** Callback parameters: an installation or account connection (`githubConnected`, `githubConnectionError`, `githubScope`) and an App created from a manifest (`githubApp`, `githubAppError`). */
const callbackParams = ['githubConnected', 'githubConnectionError', 'githubScope', 'githubApp', 'githubAppError'];
const chiefReturnErrorKey = 'studio.githubChiefReturnError';

/** User-facing message for a GitHub OAuth callback error code (`flows::failure_cause` / `personal_failure_cause`). */
export function gitHubConnectionErrorMessage(code: string, organization = false): string {
  if (!organization) {
    switch (code) {
      case 'forbidden': return 'GitHub did not authorize your account. Try again.';
      case 'expired': return 'That GitHub sign-in link expired or was already used. Try again.';
      default: return 'GitHub did not finish linking your account. Try again.';
    }
  }
  switch (code) {
    case 'not-installed': return 'This GitHub account has write access to no repository the App is installed on. Install the App on the account or organization that owns the repository, or add the repository to the App’s repository list. Then try again.';
    case 'finish-in-studio': return 'The GitHub App is installed. Go back to where you started and continue there.';
    case 'requested': return 'A GitHub organization owner must approve the install. Then select Reconnect.';
    case 'expired': return 'That GitHub connect link expired or was already used. Try again.';
    case 'forbidden': return 'This GitHub user needs write access to a repository in the installation, and you must be an organization admin.';
    case 'conflict': return 'That GitHub account or installation conflicts with an existing connection.';
    default: return 'GitHub did not finish connecting. Try again.';
  }
}

/** When a blocked-popup OAuth flow started in Web Chief (`#system…`) returns to `/?githubConnected=1`
 * or `/?githubConnectionError=…`, restore that Chief hash instead of opening Settings, and stash any
 * error for `ChiefGitHubCard` to display inline. */
export function restoreChiefGitHubReturnHash(): boolean {
  const params = new URLSearchParams(window.location.search);
  const hasConnect = params.has('githubConnected') || params.has('githubConnectionError');
  if (!hasConnect || params.has('githubApp') || params.has('githubAppError')) return false;
  let savedHash: string | null = null;
  try { savedHash = sessionStorage.getItem(githubReturnHashKey); } catch { return false; }
  if (!savedHash || !savedHash.startsWith('#system')) return false;
  try {
    sessionStorage.removeItem(githubReturnHashKey);
    sessionStorage.removeItem(installationsStartedHereKey);
    const errorCode = params.get('githubConnectionError');
    if (errorCode) {
      sessionStorage.setItem(chiefReturnErrorKey, JSON.stringify({
        code: errorCode,
        organization: params.get('githubScope') === 'organization',
      }));
    }
  } catch { /* ignore storage failure */ }
  for (const name of ['githubConnected', 'githubConnectionError', 'githubScope']) params.delete(name);
  const query = params.toString();
  window.history.replaceState(null, '', `${window.location.pathname}${query ? `?${query}` : ''}${savedHash}`);
  return true;
}

/** Consume any same-tab OAuth return error stashed for `ChiefGitHubCard`. */
export function takeChiefGitHubReturnError(): string | null {
  try {
    const raw = sessionStorage.getItem(chiefReturnErrorKey);
    if (!raw) return null;
    sessionStorage.removeItem(chiefReturnErrorKey);
    const parsed = JSON.parse(raw) as { code?: unknown; organization?: unknown };
    if (typeof parsed.code === 'string' && parsed.code) {
      return gitHubConnectionErrorMessage(parsed.code, parsed.organization === true);
    }
  } catch { /* ignore storage failure */ }
  return null;
}

/** The callback's result, read once and removed from the address bar. */
export function takeGitHubCallbackResult(): { connected: boolean; connectionError: string | null; organization: boolean; startedHere: boolean; appCreated: boolean; appError: string | null } | null {
  if (!gitHubCallbackPending()) return null;
  const params = new URLSearchParams(window.location.search);
  const startedHere = sessionStorage.getItem(installationsStartedHereKey) !== null;
  sessionStorage.removeItem(installationsStartedHereKey);
  const result = {
    connected: params.has('githubConnected'),
    connectionError: params.get('githubConnectionError'),
    organization: params.get('githubScope') === 'organization', startedHere,
    appCreated: params.get('githubApp') === 'created', appError: params.get('githubAppError'),
  };
  callbackParams.forEach(name => params.delete(name));
  const query = params.toString();
  window.history.replaceState(null, '', `${window.location.pathname}${query ? `?${query}` : ''}${window.location.hash}`);
  return result;
}

/** The settings page a pending callback returns to. */
export const gitHubCallbackPage = (): 'personal-source' | 'organization-source' | 'instance-source' => {
  const params = new URLSearchParams(window.location.search);
  if (params.has('githubApp') || params.has('githubAppError')) return 'instance-source';
  return params.get('githubScope') === 'organization' ? 'organization-source' : 'personal-source';
};

export const gitHubCallbackPending = () => {
  const params = new URLSearchParams(window.location.search);
  return callbackParams.some(name => name !== 'githubScope' && params.has(name));
};

/** The GitHub App this Studio uses. `available`: this Studio can take its own App; when false, it offers no change. `own`: the tenant's own App is in use, or the platform App (false); null where this Studio cannot tell. `connected`: the installations connected and the members linked; the App changes only while both are zero. */
export type GitHubAppData = { available: boolean; app: { slug: string; own: boolean | null } | null; callbackUrl: string; connected: { installations: number; members: number } };
export type GitHubAppCredentials = { appId: number; clientId: string; slug: string; privateKey: string; clientSecret: string };

const gitHubApp = '/api/v1/admin/github/app';
export const loadGitHubApp = (signal?: AbortSignal) => request<GitHubAppData>(gitHubApp, { signal });
export const saveOwnGitHubApp = (credentials: GitHubAppCredentials) => { clearInFlightGitHubOverviews(); return request<GitHubAppData>(gitHubApp, { method: 'PUT', body: JSON.stringify(credentials) }); };
export const returnToHamsterGitHubApp = () => { clearInFlightGitHubOverviews(); return request<GitHubAppData>(gitHubApp, { method: 'DELETE' }); };
/** `remains`: why something is still connected, in the server's words; null when nothing is. */
export const disconnectGitHubForEveryone = () => { clearInFlightGitHubOverviews(); return request<GitHubAppData & { remains: string | null }>(`${gitHubApp}/disconnect`, { method: 'POST' }); };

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
  expired: 'That app setup expired. To start again, select Create your own app.',
  refused: 'GitHub did not accept the new app. The app in use did not change. To start again, select Create your own app.',
  connected: 'GitHub was connected while you created the app, so the app in use did not change. Disconnect GitHub for everyone, then select Create your own app again.',
}[code] ?? `${PRODUCT_NAME} could not confirm the app setup. Reload this page to see which app is in use.`);
