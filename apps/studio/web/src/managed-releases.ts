import { request } from './api';

export function releasesRoute(hash: string): { projectId: string | null } | null {
  if (hash === '#releases' || hash === '#settings/releases') return { projectId: null };
  const legacy = /^#settings\/projects\/([^/]+)\/releases$/.exec(hash);
  if (legacy) {
    try { return { projectId: decodeURIComponent(legacy[1]) }; } catch { return null; }
  }
  return hash.startsWith('#releases?')
    ? { projectId: new URLSearchParams(hash.slice('#releases?'.length)).get('project') }
    : null;
}

export type ReleaseConfiguration = {
  mode: 'disabled' | 'build_only' | 'publish' | 'deploy'; revision: number; recipe: string; platform: string;
  requiredChecks: string[]; environment?: string; variableNames?: string[]; secretNames?: string[]; publicationMethod?: 'destination' | 'recipe'; publicationSecretNames?: string[]; deploymentSecretNames?: string[]; source: { provider: string; repositoryId: string; branch: string };
};
export type ReleaseBuild = {
  id: string; state: 'queued' | 'running' | 'succeeded' | 'failed' | 'superseded';
  queued_at?: number; started_at?: number; finished_at?: number;
  source: { commit_sha: string; tree_sha: string; branch_ref: string };
  configuration?: { recipe?: string; platform?: string; environment?: string; source_inputs?: Record<string, { commit_sha?: string }>; artifact_inputs?: Record<string, { artifacts?: { name: string }[] }> };
  change?: { title?: string; files?: string[]; author?: string };
};
type BuildFile = { name: string; size: number } & ({ sha384: string } | { sha256: string });
export type BuildDetails = {
  build: ReleaseBuild;
  result: null | { completed_at?: number; logs?: BuildFile[]; outcome: { status: string; code?: string; checks?: { name: string; passed: boolean }[]; artifacts?: BuildFile[] } };
  actions?: { id: string; phase: 'publication' | 'deployment'; state: string; attempt: number; failure_code: string | null; logs?: { name: string; sha256: string; size: number }[] }[];
  publications: { id: string; state: string; failure_code: string | null }[];
};
export type ReleaseOverview = { available: boolean; configuration: ReleaseConfiguration | null; configurationEditable?: boolean; repositories?: { repositoryId: string; name: string }[]; builds: ReleaseBuild[]; source?: { provider: string; repositoryId: string; name: string; branch: string } | null; publicationAvailable?: boolean; postBuildAvailable?: boolean; variablesChanged?: boolean };
export type BuildSettings = { mode: 'disabled' | 'build_only' | 'publish' | 'deploy'; publicationMethod?: 'destination' | 'recipe'; recipe: string; platform: string; requiredChecks: string[]; expectedRevision: number; environment?: string };
const path = (org: string, project: string) => `/api/v1/admin/organizations/${encodeURIComponent(org)}/projects/${encodeURIComponent(project)}/releases`;
const query = (repository?: string | null) => repository ? `?repositoryId=${encodeURIComponent(repository)}` : '';
export const loadReleases = (org: string, project: string, signal?: AbortSignal, repository?: string | null) => request<ReleaseOverview>(`${path(org, project)}${query(repository)}`, { signal });
export const saveReleaseSettings = (org: string, project: string, input: BuildSettings, repository?: string | null) => request<ReleaseConfiguration>(`${path(org, project)}${query(repository)}`, { method: 'PUT', body: JSON.stringify(input) });
export const loadBuildDetails = (org: string, project: string, build: string, signal?: AbortSignal, repository?: string | null) => request<BuildDetails>(`${path(org, project)}/builds/${encodeURIComponent(build)}${query(repository)}`, { signal });

export const artifactDownload = (org: string, project: string, build: string, digest: string, repository?: string | null) => `${path(org, project)}/builds/${encodeURIComponent(build)}/artifacts/${encodeURIComponent(digest)}${query(repository)}`;
