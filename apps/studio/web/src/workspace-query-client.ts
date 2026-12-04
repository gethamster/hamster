import { QueryClient } from "@tanstack/react-query";
import { isTransientError } from "./api";

/** Shared workspace QueryClient configuration: respects staleTime on focus instead of refetching unconditionally. */
export function createWorkspaceQueryClient() {
  return new QueryClient({
    defaultOptions: {
      queries: {
        staleTime: 30_000,
        gcTime: 5 * 60_000,
        retry: (attempt, error) => attempt < 1 && isTransientError(error),
        refetchOnWindowFocus: true,
      },
    },
  });
}
