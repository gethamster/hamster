import { request } from './api';

export type SourceMerge = {
  id: string;
  provider: 'github' | 'our_git';
  repositoryId: string;
  branchRef: string;
  commitSha: string;
  treeSha: string;
  approvalReference: string;
  mergedAt: string;
  observedAt: string;
};
const sourcePath=(org:string,project:string)=>`/api/v1/admin/organizations/${encodeURIComponent(org)}/projects/${encodeURIComponent(project)}/source`;
export const loadSourceMerges=(org:string,project:string,signal?:AbortSignal)=>request<{revisions:SourceMerge[]}>(`${sourcePath(org,project)}/merged-revisions`,{signal});
export const refreshSourceMerges=(org:string,project:string,signal?:AbortSignal)=>request<{revisionIds:string[];unavailableRepositories:string[]}>(`${sourcePath(org,project)}/github/refresh`,{method:'POST',signal});
