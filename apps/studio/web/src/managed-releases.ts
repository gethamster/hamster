import { request } from './api';

export type ReleaseConfiguration = {
  mode: 'disabled' | 'build_only' | 'publish' | 'deploy'; revision: number; recipe: string; platform: string;
  requiredChecks: string[]; environment?: string; variableNames?: string[]; secretNames?: string[]; source: { provider: string; repositoryId: string; branch: string };
};
export type ReleaseBuild = {
  id: string; state: 'queued' | 'running' | 'succeeded' | 'failed';
  source: { commit_sha: string; tree_sha: string; branch_ref: string };
};
export type BuildDetails = {
  build: ReleaseBuild;
  result: null | { outcome: { status: string; code?: string; checks?: { name: string; passed: boolean }[]; artifacts?: { name: string; size: number; sha256: string }[] } };
  publications: { id: string; state: string; failure_code: string | null }[];
};
export type ReleaseOverview = { available: boolean; configuration: ReleaseConfiguration | null; builds: ReleaseBuild[]; source?: { provider: string; repositoryId: string; name: string; branch: string } | null; publicationAvailable?: boolean; variablesChanged?: boolean };
export type BuildSettings = { mode: 'disabled' | 'build_only' | 'publish'; recipe: string; platform: string; requiredChecks: string[]; expectedRevision: number; environment?: string };
const path = (org: string, project: string) => `/api/v1/admin/organizations/${encodeURIComponent(org)}/projects/${encodeURIComponent(project)}/releases`;
export const loadReleases = (org: string, project: string, signal?: AbortSignal) => request<ReleaseOverview>(path(org, project), { signal });
export const saveReleaseSettings = (org: string, project: string, input: BuildSettings) => request<ReleaseConfiguration>(path(org, project), { method: 'PUT', body: JSON.stringify(input) });
export const loadBuildDetails = (org: string, project: string, build: string) => request<BuildDetails>(`${path(org, project)}/builds/${encodeURIComponent(build)}`);

export const artifactDownload = (org: string, project: string, build: string, digest: string) => `${path(org, project)}/builds/${encodeURIComponent(build)}/artifacts/${encodeURIComponent(digest)}`;
