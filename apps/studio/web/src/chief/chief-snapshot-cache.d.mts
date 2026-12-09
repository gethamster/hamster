import type { QueryClient } from "@tanstack/react-query";
import type { AgentStreamCursor } from "../agent-events";

export interface ConversationSnapshotLike {
  id: string;
  orgId?: string;
  projectId?: string | null;
  agentSessionId?: string | null;
  title?: string;
  createdAt?: string;
  events?: any[];
  streamCursor?: AgentStreamCursor;
  pendingMessages?: any[];
}

export function canApplyConversationResponse(params: {
  signal?: AbortSignal | null;
  expectedGeneration: number;
  currentGeneration: number;
  expectedConversationId: string | null;
  currentConversationId: string | null;
}): boolean;

export function readCachedConversationSnapshot<TSnapshot extends ConversationSnapshotLike>(
  queryClient: Pick<QueryClient, "getQueryData">,
  orgId: string,
  projectId: string,
  userId: string,
  conversationId: string | null | undefined,
): TSnapshot | undefined;

export function writeCachedConversationSnapshot<TSnapshot extends ConversationSnapshotLike>(
  queryClient: Pick<QueryClient, "getQueryData" | "setQueryData">,
  orgId: string,
  projectId: string,
  userId: string,
  conversationId: string,
  incoming: TSnapshot,
  mergeEvents?: (previous: any[], next: any[]) => any[],
): TSnapshot;

export function updateCachedConversationEvents<TSnapshot extends ConversationSnapshotLike>(
  queryClient: Pick<QueryClient, "getQueryData" | "setQueryData">,
  orgId: string,
  projectId: string,
  userId: string,
  conversationId: string | null | undefined,
  patch: {
    events: any[];
    streamCursor?: AgentStreamCursor | null;
    agentSessionId?: string | null;
    pendingMessages?: any[];
    title?: string;
  },
): void;

export function evictCachedConversationSnapshot(
  queryClient: Pick<QueryClient, "removeQueries">,
  orgId: string,
  projectId: string,
  userId: string,
  conversationId: string | null | undefined,
): void;
