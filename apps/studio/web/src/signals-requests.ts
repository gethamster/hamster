import { createContext, useContext, useEffect, useMemo, useRef, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { apiSession, request } from "./api";
import { failedReadOutcome, userMessage } from "./api-errors.mjs";
import { toast } from "./components/ui/sonner";
import { signalsQueryKey } from "./workspace-query-keys.mjs";

export const SignalActivity = createContext(true);
export const SignalScope = createContext<{ orgId: string; projectId: string; userId: string }>({
  orgId: "",
  projectId: "",
  userId: "",
});

export function useSignalRead<T>(url: string | null, pollMs: number | ((data: T | undefined) => number | false) = 0) {
  const active = useContext(SignalActivity);
  const scope = useContext(SignalScope);
  const queryClient = useQueryClient();
  const userId = scope.userId || apiSession()?.user.id || "";
  const queryKey = useMemo(
    () => signalsQueryKey(scope.orgId, scope.projectId, userId, url),
    [scope.orgId, scope.projectId, userId, url],
  );
  const asked = useRef<boolean | string>(false);
  const [refusal, setRefusal] = useState<{ key: string; message: string } | null>(null);
  const keyString = `${scope.orgId}:${scope.projectId}:${userId}:${url ?? ""}`;

  const query = useQuery<T | null>({
    queryKey,
    enabled: !!url && active,
    staleTime: 15_000,
    retry: false,
    refetchInterval: pollMs && active
      ? q => {
          if (typeof document !== "undefined" && document.hidden) return false;
          return typeof pollMs === "function" ? pollMs(q.state.data ?? undefined) : pollMs;
        }
      : false,
    queryFn: async ({ signal }) => {
      const started = asked.current;
      asked.current = false;
      try {
        const next = await request<T>(url!, { signal });
        setRefusal(current => (current?.key === keyString ? null : current));
        return next;
      } catch (cause) {
        if (signal.aborted) throw cause;
        const shown = queryClient.getQueryData<T | null>(queryKey) != null;
        const outcome = failedReadOutcome(cause, { shown, started: !!started });
        if (outcome === "toast") {
          if (typeof started === "string") toast.warning(started, { id: "signals:reload", description: userMessage(cause) });
          else toast.error(userMessage(cause), { id: "signals:refresh" });
        } else if (outcome === "refused") {
          setRefusal({ key: keyString, message: userMessage(cause) });
          queryClient.setQueryData<T | null>(queryKey, null);
        }
        throw cause;
      }
    },
  });

  const refused = refusal?.key === keyString;
  const data = !url || refused ? null : (query.data ?? null);
  const error = !url
    ? ""
    : refused
      ? refusal.message
      : !data && query.error
        ? userMessage(query.error)
        : "";
  const refresh = () => {
    asked.current = true;
    setRefusal(current => (current?.key === keyString ? null : current));
    void query.refetch();
  };
  const refreshAfter = (sentence: string) => {
    asked.current = sentence;
    setRefusal(current => (current?.key === keyString ? null : current));
    void query.refetch();
  };
  return { data, error, refused, loading: !!url && !data && !error, refresh, refreshAfter };
}

type Collection = "items" | "spans";
type Page<T> = Partial<Record<Collection, T[]>> & { next_cursor?: string | null };

export function useSignalPages<T>(url: string | null, collection: Collection = "items") {
  const active = useContext(SignalActivity);
  const first = useSignalRead<Page<T>>(url);
  const [more, setMore] = useState<{ first: Page<T>; items: T[]; cursor: string | null; error: string; refused: boolean } | null>(null);
  const [loadingMore, setLoadingMore] = useState(false);
  const pending = useRef<AbortController | null>(null);
  const current = more?.first === first.data ? more : null;
  const items = [...(first.data?.[collection] ?? []), ...(current?.items ?? [])];
  const cursor = current ? current.cursor : first.data?.next_cursor;

  useEffect(() => () => {
    pending.current?.abort();
    pending.current = null;
  }, [url, first.data, active]);

  async function next() {
    if (!active || !url || !first.data || !cursor || pending.current) return;
    const controller = new AbortController();
    pending.current = controller;
    setLoadingMore(true);
    const state = { first: first.data, items: current?.items ?? [], cursor, error: "", refused: false };
    setMore(state);
    try {
      const page = await request<Page<T>>(`${url}${url.includes("?") ? "&" : "?"}cursor=${encodeURIComponent(cursor)}`, { signal: controller.signal });
      if (!controller.signal.aborted) setMore({ ...state, items: [...state.items, ...(page[collection] ?? [])], cursor: page.next_cursor ?? null });
    } catch (cause) {
      if (!controller.signal.aborted) {
        const message = userMessage(cause);
        const outcome = failedReadOutcome(cause, { shown: true, started: true });
        setMore({ ...state, error: message, refused: outcome === "refused" });
        if (outcome === "toast") toast.error(message, { id: "signals:load-more" });
      }
    } finally {
      if (pending.current === controller) {
        pending.current = null;
        setLoadingMore(false);
      }
    }
  }

  // A refused page drops the whole list; Retry reloads the first page.
  if (current?.refused) return { ...first, data: null, error: current.error, items: [], next, hasMore: false, loadingMore: false, moreError: "" };
  return { ...first, items, next, hasMore: !!cursor, loadingMore: loadingMore && !!pending.current, moreError: current?.error ?? "" };
}

export function useSignalSearch(value: string) {
  const [query, setQuery] = useState(value);
  useEffect(() => {
    const timer = setTimeout(() => setQuery(value), 250);
    return () => clearTimeout(timer);
  }, [value]);
  return query;
}
