import { createContext, useContext, useEffect, useEffectEvent, useMemo, useRef, useState } from "react";
import { useQuery, useQueryClient, type Query } from "@tanstack/react-query";
import { apiSession, request } from "./api";
import { failedReadOutcome, userMessage } from "./api-errors.mjs";
import { toast } from "./components/ui/sonner";
import { signalWindow } from "./signals.mjs";
import { signalsQueryKey } from "./workspace-query-keys.mjs";

export const SignalActivity = createContext(true);
export const SignalScope = createContext<{ orgId: string; projectId: string; userId: string }>({
  orgId: "",
  projectId: "",
  userId: "",
});

export function useSignalRead<T>(
  url: string | null,
  pollMs: number | ((data: T | undefined) => number | false) = 0,
  read: (url: string, options: RequestInit) => Promise<T> = request<T>,
  refetchOnWindowFocus?: (query: Query<T | null>) => boolean,
) {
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
    ...(refetchOnWindowFocus && { refetchOnWindowFocus }),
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
        const next = await read(url!, { signal });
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

type WindowedResult<T> = { result: T; url: string; window?: ReturnType<typeof signalWindow> };

export function useWindowedSignalRead<T>(
  url: string | null,
  hours?: number,
  refetchOnWindowFocus?: (query: Query<WindowedResult<T> | null>) => boolean,
) {
  const key = url && hours != null ? `${url}#${hours}` : url;
  return useSignalRead<WindowedResult<T>>(key, 0, async (_, options) => {
    const window = hours == null ? undefined : signalWindow(hours);
    const separator = url!.includes("?") ? "&" : "?";
    const readUrl = window ? `${url}${separator}${new URLSearchParams(window)}` : url!;
    return { result: await request<T>(readUrl, options), url: readUrl, window };
  }, refetchOnWindowFocus);
}

type Collection = "items" | "spans";
type Page<T> = Partial<Record<Collection, T[]>> & { next_cursor?: string | null };

const automaticPageLimit = 3;

export function useSignalPages<T>(
  url: string | null, collection: Collection = "items", hours?: number,
  visible?: (item: T) => boolean, inlineMoreError = false,
) {
  const active = useContext(SignalActivity);
  const [more, setMore] = useState<{
    first: WindowedResult<Page<T>>; items: T[]; cursor: string | null; error: string; refused: boolean; automaticPages: number;
  } | null>(null);
  const [loadingMore, setLoadingMore] = useState<"automatic" | "manual" | null>(null);
  const pending = useRef<AbortController | null>(null);
  const first = useWindowedSignalRead<Page<T>>(url, hours, query => {
    return !more || more.first !== query.state.data || more.refused || (!more.items.length && !pending.current);
  });
  const snapshot = first.data;
  const page = snapshot?.result ?? null;
  const current = more?.first === snapshot ? more : null;
  const items = [...(page?.[collection] ?? []), ...(current?.items ?? [])];
  const cursor = current ? current.cursor : page?.next_cursor;

  useEffect(() => () => {
    pending.current?.abort();
    pending.current = null;
  }, [url, hours, snapshot, active]);

  function next() { return loadPage(false); }

  async function loadPage(automatic: boolean) {
    const pageUrl = snapshot?.url;
    if (!active || !snapshot || !pageUrl || !page || !cursor || pending.current) return;
    const controller = new AbortController();
    pending.current = controller;
    setLoadingMore(automatic ? "automatic" : "manual");
    const state = {
      first: snapshot, items: current?.items ?? [], cursor, error: "", refused: false,
      automaticPages: (current?.automaticPages ?? 0) + Number(automatic),
    };
    setMore(state);
    try {
      const loaded = await request<Page<T>>(`${pageUrl}${pageUrl.includes("?") ? "&" : "?"}cursor=${encodeURIComponent(cursor)}`, { signal: controller.signal });
      if (!controller.signal.aborted) setMore({ ...state, items: [...state.items, ...(loaded[collection] ?? [])], cursor: loaded.next_cursor ?? null });
    } catch (cause) {
      if (!controller.signal.aborted) {
        const message = userMessage(cause);
        const outcome = failedReadOutcome(cause, { shown: true, started: true });
        setMore({ ...state, error: message, refused: outcome === "refused" });
        if (outcome === "toast" && !(inlineMoreError && visible && !items.some(visible))) {
          toast.error(message, { id: "signals:load-more" });
        }
      }
    } finally {
      if (pending.current === controller) {
        pending.current = null;
        setLoadingMore(null);
      }
    }
  }

  const pageInFlight = !!loadingMore && !!pending.current;
  const shouldLoadAutomatically = !!(active && cursor && visible && !items.some(visible) && !current?.error
    && (current?.automaticPages ?? 0) < automaticPageLimit);
  const checkingMore = (pageInFlight && loadingMore === "automatic") || (!pageInFlight && shouldLoadAutomatically);
  const loadAutomatically = useEffectEvent(() => { void loadPage(true); });
  useEffect(() => {
    if (shouldLoadAutomatically && !pending.current) loadAutomatically();
  }, [shouldLoadAutomatically, cursor, pageInFlight, snapshot]);

  // A refused page drops the whole list; Retry reloads the first page.
  if (current?.refused) return { ...first, data: null, error: current.error, items: [], next, checkingMore: false, hasMore: false, loadingMore: false, moreError: "" };
  return { ...first, data: page, items, next, checkingMore, hasMore: !!cursor, loadingMore: pageInFlight, moreError: current?.error ?? "" };
}

export function useSignalSearch(value: string) {
  const [query, setQuery] = useState(value);
  useEffect(() => {
    const timer = setTimeout(() => setQuery(value), 250);
    return () => clearTimeout(timer);
  }, [value]);
  return query;
}
