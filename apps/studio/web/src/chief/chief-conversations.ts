import { useCallback } from "react";
import { useQuery, useQueryClient, type QueryClient } from "@tanstack/react-query";
import { apiSession, post, request } from "../api";
import { userMessage } from "../api-errors.mjs";
import { chiefConversationsKey, chiefEndedQuestionsKey } from "../workspace-query-keys.mjs";

export const CHIEF_CONVERSATIONS_STALE_TIME = 30_000;
const EMPTY_CONVERSATIONS: ChiefConversation[] = [];
const EMPTY_ENDED_QUESTIONS: EndedQuestion[] = [];

export type StartedBy = "studio" | "own_agent" | "teammate_agent" | "automation";
export type Produced = { kind: "thread" | "document"; id: string; title: string; studioUrl?: string };
/** A Chief conversation as Studio stores it: the same fields MCP's `read discovery` returns. */
export type ChiefConversation = {
  id: string;
  title: string;
  startedBy: StartedBy;
  client: string | null;
  createdAt: string;
  firstAsk: string | null;
  produced: Produced[];
  waiting: number;
  endedQuestions: number;
  state: "waiting" | "ended" | "active";
  /** The first question waiting for the member's answer, as one line with its options. */
  question?: WaitingQuestion | null;
};
export type WaitingQuestion = {
  requestId: string;
  question: string;
  options: { id: string; label: string }[];
  allowFreeform: boolean;
  links: { label: string; url: string }[];
};
/** A question that ended unanswered, with why (`reason`) and what the person can do (`step`). */
export type EndedQuestion = { requestId: string; prompt: string; question?: string; ending?: string; reason?: string; step?: string; endedAt?: string | null };

/** Invalidates the cached Chief conversations list for the given org/project so mutations refresh it. */
export function invalidateChiefConversations(queryClient: QueryClient, orgId: string, projectId: string) {
  const userId = apiSession()?.user.id || "";
  return queryClient.invalidateQueries({ queryKey: chiefConversationsKey(orgId, projectId, userId) });
}

/** The member's Chief conversations in the project, newest first, cached via TanStack Query. */
export function useChiefConversations(orgId: string, projectId: string, active: boolean) {
  const queryClient = useQueryClient();
  const userId = apiSession()?.user.id || "";
  const queryKey = chiefConversationsKey(orgId, projectId, userId);
  const query = useQuery<ChiefConversation[]>({
    queryKey,
    enabled: active && !!orgId && !!projectId,
    staleTime: CHIEF_CONVERSATIONS_STALE_TIME,
    queryFn: ({ signal }) => {
      const params = new URLSearchParams({ orgId, chief: "true", projectId });
      return request<ChiefConversation[]>(`/api/v1/conversations?${params}`, { signal });
    },
  });
  const invalidate = useCallback(() => {
    void queryClient.invalidateQueries({ queryKey });
  }, [queryClient, orgId, projectId, userId]);
  return {
    items: query.data ?? EMPTY_CONVERSATIONS,
    loaded: query.isFetched,
    error: query.error && !query.data ? userMessage(query.error) : "",
    invalidate,
  };
}

/** Invalidates the cached ended questions for a Chief conversation. */
export function invalidateChiefEndedQuestions(queryClient: QueryClient, orgId: string, projectId: string, conversationId: string | null) {
  if (!conversationId) return;
  const userId = apiSession()?.user.id || "";
  return queryClient.invalidateQueries({ queryKey: chiefEndedQuestionsKey(orgId, projectId, userId, conversationId) });
}

/** A conversation's questions whose session ended, for `active` conversations only, cached via TanStack Query. */
export function useEndedQuestions(orgId: string, projectId: string, conversationId: string | null, active: boolean) {
  const queryClient = useQueryClient();
  const userId = apiSession()?.user.id || "";
  const queryKey = chiefEndedQuestionsKey(orgId, projectId, userId, conversationId);
  const query = useQuery<EndedQuestion[]>({
    queryKey,
    enabled: active && !!orgId && !!projectId && !!conversationId,
    staleTime: CHIEF_CONVERSATIONS_STALE_TIME,
    queryFn: async ({ signal }) => {
      const result = await request<{ endedQuestions?: EndedQuestion[] }>(
        `/api/v1/conversations/${encodeURIComponent(conversationId!)}/ended-questions`,
        { signal },
      );
      return result.endedQuestions ?? EMPTY_ENDED_QUESTIONS;
    },
  });
  const invalidate = useCallback(() => {
    if (!conversationId) return;
    void queryClient.invalidateQueries({ queryKey });
  }, [queryClient, orgId, projectId, userId, conversationId]);
  return {
    items: conversationId ? (query.data ?? EMPTY_ENDED_QUESTIONS) : EMPTY_ENDED_QUESTIONS,
    invalidate,
  };
}

/** Dismisses an ended question: it can no longer be answered. */
export function dismissQuestion(conversationId: string, requestId: string) {
  return post(`/api/v1/conversations/${encodeURIComponent(conversationId)}/inputs/${encodeURIComponent(requestId)}/dismissal`, {});
}
