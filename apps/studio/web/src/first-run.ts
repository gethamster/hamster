import { useQuery } from '@tanstack/react-query';
import { request } from './api';

export type FirstRunStatus = {
  sourceConnected: boolean;
  ourGitAvailable: boolean;
  ourGitCreationAvailable: boolean;
  localAgentConnected: boolean;
  codingSubscription: boolean;
  hostedCoding: boolean;
};

/** Optional guidance reads in parallel with the page, never as a render prerequisite. */
export function useFirstRun(userId: string, orgId: string, projectId: string, active: boolean) {
  return useQuery({
    queryKey: ['first-run', userId, orgId, projectId],
    queryFn: ({ signal }) => request<FirstRunStatus>(`/api/v1/organizations/${encodeURIComponent(orgId)}/projects/${encodeURIComponent(projectId)}/first-run`, { signal }),
    enabled: active && !!orgId && !!projectId,
    staleTime: 60_000,
    refetchOnWindowFocus: true,
  });
}
