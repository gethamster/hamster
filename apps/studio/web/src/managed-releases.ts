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
  id: string; state: 'queued' | 'running' | 'succeeded' | 'failed';
  source: { commit_sha: string; tree_sha: string; branch_ref: string };
};
export type BuildDetails = {
  build: ReleaseBuild;
  result: null | { outcome: { status: string; code?: string; checks?: { name: string; passed: boolean }[]; artifacts?: { name: string; size: number; sha256: string }[] } };
  actions?: { id: string; phase: 'publication' | 'deployment'; state: string; attempt: number; failure_code: string | null }[];
  publications: { id: string; state: string; failure_code: string | null }[];
};
export type ReleaseOverview = { available: boolean; configuration: ReleaseConfiguration | null; configurationEditable?: boolean; builds: ReleaseBuild[]; source?: { provider: string; repositoryId: string; name: string; branch: string } | null; publicationAvailable?: boolean; postBuildAvailable?: boolean; variablesChanged?: boolean };
export type BuildSettings = { mode: 'disabled' | 'build_only' | 'publish' | 'deploy'; publicationMethod?: 'destination' | 'recipe'; recipe: string; platform: string; requiredChecks: string[]; expectedRevision: number; environment?: string };
const path = (org: string, project: string) => `/api/v1/admin/organizations/${encodeURIComponent(org)}/projects/${encodeURIComponent(project)}/releases`;
export const loadReleases = (org: string, project: string, signal?: AbortSignal) => request<ReleaseOverview>(path(org, project), { signal });
export const saveReleaseSettings = (org: string, project: string, input: BuildSettings) => request<ReleaseConfiguration>(path(org, project), { method: 'PUT', body: JSON.stringify(input) });
export const loadBuildDetails = (org: string, project: string, build: string, signal?: AbortSignal) => request<BuildDetails>(`${path(org, project)}/builds/${encodeURIComponent(build)}`, { signal });

export const artifactDownload = (org: string, project: string, build: string, digest: string) => `${path(org, project)}/builds/${encodeURIComponent(build)}/artifacts/${encodeURIComponent(digest)}`;
