import { post, request } from './api';

/** A member's personal Git credential for Our Git (decision c54d5743). It has no rights of its own: each use checks the member's live project rights, capped by `ceiling`. */
export type GitConnection = {
  id: string;
  label: string;
  ceiling: 'read' | 'write';
  createdAt: string;
  expiresAt: string;
  lastUsedAt: string | null;
  lastUsedAddress: string | null;
  status: 'connected' | 'expired' | 'revoked';
  issuedBy: 'browser' | 'settings';
};
export type GitConnectionsData = {
  connections: GitConnection[];
  /** `<origin>/git`: every Our Git clone address starts with it. */
  gitUrl: string;
};
export type GitLifetime = 7 | 30;
export type GitAccess = { connection: GitConnection; token: string };
const base = '/api/v1/git-connections';

export const loadGitConnections = (signal?: AbortSignal) => request<GitConnectionsData>(base, { signal });
export const createGitConnection = (label: string, ceiling: GitConnection['ceiling'], expiresInDays: GitLifetime) =>
  post<GitAccess>(base, { label, ceiling, expiresInDays });
export const revokeGitConnection = (id: string) => request<void>(`${base}/${encodeURIComponent(id)}`, { method: 'DELETE' });
/** An admin ends every Git connection of one member (manage access). */
export const revokeMemberGitConnections = (memberId: string) =>
  request<{ revoked: number }>(`${base}?memberId=${encodeURIComponent(memberId)}`, { method: 'DELETE' });

/**
 * The lines a person runs to use a token they created by hand: Git asks for it as the password once and its own helper keeps it.
 * The setting names `<origin>/git`, so it applies to this instance's Our Git only.
 */
export function gitSetupLines(gitUrl: string) {
  return [`git config --global credential.${gitUrl}.username hamster-oss`, `git clone ${gitUrl}/<owner>/<repository>.git`];
}
