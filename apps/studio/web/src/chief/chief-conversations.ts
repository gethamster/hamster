import { useEffect, useState } from "react";
import { post, request } from "../api";
import { userMessage } from "../api-errors.mjs";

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

/** The member's Chief conversations in the project, newest first, reloaded when `revision` moves. */
export function useChiefConversations(orgId: string, projectId: string, active: boolean, revision: number) {
  const [state, setState] = useState<{ items: ChiefConversation[]; loaded: boolean; error: string }>({ items: [], loaded: false, error: "" });
  useEffect(() => {
    if (!active || !orgId || !projectId) return;
    const abort = new AbortController();
    const params = new URLSearchParams({ orgId, chief: "true", projectId });
    request<ChiefConversation[]>(`/api/v1/conversations?${params}`, { signal: abort.signal })
      .then(items => setState({ items, loaded: true, error: "" }))
      .catch(cause => { if (!abort.signal.aborted) setState(current => ({ ...current, loaded: true, error: userMessage(cause) })); });
    return () => abort.abort();
  }, [orgId, projectId, active, revision]);
  return state;
}

/** A conversation's questions whose session ended, for `active` conversations only. */
export function useEndedQuestions(conversationId: string | null, active: boolean, revision: number) {
  const [questions, setQuestions] = useState<EndedQuestion[]>([]);
  useEffect(() => {
    setQuestions([]);
    if (!active || !conversationId) return;
    const abort = new AbortController();
    request<{ endedQuestions?: EndedQuestion[] }>(`/api/v1/conversations/${encodeURIComponent(conversationId)}/ended-questions`, { signal: abort.signal })
      .then(result => setQuestions(result.endedQuestions ?? []))
      .catch(() => { if (!abort.signal.aborted) setQuestions([]); });
    return () => abort.abort();
  }, [conversationId, active, revision]);
  return questions;
}

/** Dismisses an ended question: it can no longer be answered. */
export function dismissQuestion(conversationId: string, requestId: string) {
  return post(`/api/v1/conversations/${encodeURIComponent(conversationId)}/inputs/${encodeURIComponent(requestId)}/dismissal`, {});
}
