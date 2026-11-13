import { createContext, useContext, useEffect, useRef, useState } from "react";
import { request } from "./api";
import { failedReadOutcome, userMessage } from "./api-errors.mjs";
import { toast } from "./components/ui/sonner";
import { reloadWarning } from "./run-action";

export const SignalActivity = createContext(true);

export function useSignalRead<T>(url: string | null, pollMs = 0) {
  const active = useContext(SignalActivity);
  const [result, setResult] = useState<{ url: string; data: T | null; error: string; refused: boolean } | null>(null);
  const [attempt, setAttempt] = useState(0);
  const asked = useRef<boolean | string>(false);
  const data = result?.url === url ? result.data : null;
  // A ref, because the load closure outlives this render.
  const shown = useRef(data);
  shown.current = data;

  useEffect(() => {
    if (!url || !active) return;
    const controller = new AbortController();
    const person = asked.current;
    asked.current = false;
    let timer: ReturnType<typeof setTimeout>;
    async function load(path: string, started: boolean | string) {
      try {
        const next = await request<T>(path, { signal: controller.signal });
        if (!controller.signal.aborted) setResult({ url: path, data: next, error: "", refused: false });
      } catch (cause) {
        if (controller.signal.aborted) return;
        const outcome = failedReadOutcome(cause, { shown: !!shown.current, started: !!started });
        if (outcome === "toast") {
          if (typeof started === "string") reloadWarning(started, "signals:reload", cause);
          else toast.error(userMessage(cause), { id: "signals:refresh" });
        } else if (outcome !== "silent") setResult({ url: path, data: null, error: userMessage(cause), refused: outcome === "refused" });
      } finally {
        if (!controller.signal.aborted && pollMs) timer = setTimeout(() => void load(path, false), pollMs);
      }
    }
    void load(url, person);
    return () => { controller.abort(); clearTimeout(timer); };
  }, [url, attempt, pollMs, active]);

  const error = result?.url === url ? result.error : "";
  const refused = result?.url === url && result.refused;
  const refresh = () => { asked.current = true; setAttempt(value => value + 1); };
  /** Reloads after the person's own change: a failure over data warns that the change stands and the latest `subject` did not load. */
  const refreshAfter = (subject: string) => { asked.current = subject; setAttempt(value => value + 1); };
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
