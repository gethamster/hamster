import { apiSession, ApiError, request } from './api';
import type { ChangeState } from './change-labels.mjs';

export type ReleaseChange = {
  id: string; provider: 'our_git' | 'github'; title: string;
  repositoryId: string; repository: string; branch: string; baseBranch: string;
  headSha: string; baseSha?: string; threadId?: string; url?: string; author?: string;
  state: ChangeState;
  latestChangeId?: string;
  mergeSha?: string; blockers: string[]; canReview: boolean; canApprove: boolean; canReject?: boolean;
  checks: { name: string; state: 'pending' | 'passed' | 'failed' }[];
  files?: { path: string; status: string; additions: number; deletions: number; patch?: string }[];
  diff?: string;
};

export type ChangeOverview = { changes: ReleaseChange[]; errors?: string[] };
const path = (org: string, project: string) => `/api/v1/admin/organizations/${encodeURIComponent(org)}/projects/${encodeURIComponent(project)}/releases/changes`;
export const loadChanges = (org: string, project: string, signal?: AbortSignal) => request<ChangeOverview>(path(org, project), { signal });
export const loadRecordedChanges = (org: string, project: string, signal: AbortSignal) => request<ChangeOverview>(`${path(org, project)}?recorded=true`, { signal });
export const loadChange = (org: string, project: string, id: string, signal?: AbortSignal) => request<ReleaseChange>(`${path(org, project)}/${encodeURIComponent(id)}`, { signal });

const pendingOperations = new Map<string, string>();

// An uncertain response must survive reload with the same operation and reviewed revision.
export async function changeAction(org: string, project: string, change: ReleaseChange, action: 'review' | 'approve' | 'reject') {
  const key = `studio:${apiSession()?.user.id}:release:${org}:${project}:${change.id}:${action}:${change.headSha}:${change.baseSha ?? ''}`;
  let operationId: string | null = pendingOperations.get(key) ?? null;
  try { operationId ??= sessionStorage.getItem(key); } catch { /* Storage is optional. */ }
  operationId ??= crypto.randomUUID();
  pendingOperations.set(key, operationId);
  try { sessionStorage.setItem(key, operationId); } catch { /* The mounted review retains its operation below. */ }
  const body = { operationId, headSha: change.headSha, ...(action === 'approve' && change.baseSha ? { baseSha: change.baseSha } : {}) };
  try {
    const value = await request<ReleaseChange>(`${path(org, project)}/${encodeURIComponent(change.id)}/${action}`, { method: 'POST', body: JSON.stringify(body) });
    pendingOperations.delete(key);
    try { sessionStorage.removeItem(key); } catch { /* Storage is optional. */ }
    return value;
  } catch (error) {
    if (error instanceof ApiError && error.status < 500) { pendingOperations.delete(key); try { sessionStorage.removeItem(key); } catch { /* Storage is optional. */ } }
    throw error;
  }
}

export type ReleaseLocation = { view: 'changes' | 'builds' | 'tracks'; change: string | null; track: string | null; file: string | null; imported: boolean; build: string | null; repository: string | null };
export function releaseLocation(): ReleaseLocation {
  const query = new URLSearchParams(window.location.hash.split('?')[1] ?? '');
  return { view: query.get('view') === 'tracks' ? 'tracks' : query.get('view') === 'builds' ? 'builds' : 'changes', change: query.get('change'), track: query.get('track'), file: query.get('file'), imported: query.get('review') === 'imported', build: query.get('build'), repository: query.get('repository') };
}
export function navigateReleases(project: string | null, patch: Partial<ReleaseLocation>, replace = false) {
  const next = { ...releaseLocation(), ...patch };
  const query = new URLSearchParams();
  if (project) query.set('project', project);
  if (next.view === 'tracks') { query.set('view', 'tracks'); if (next.track) query.set('track', next.track); }
  else if (next.view === 'builds') { query.set('view', 'builds'); if (next.build) query.set('build', next.build); if (next.repository) query.set('repository', next.repository); }
  else { if (next.imported) query.set('review', 'imported'); if (next.change) query.set('change', next.change); if (next.file) query.set('file', next.file); }
  const hash = `#releases${query.size ? `?${query}` : ''}`;
  if (window.location.hash === hash) return;
  if (replace) window.location.replace(hash); else window.location.hash = hash;
}
