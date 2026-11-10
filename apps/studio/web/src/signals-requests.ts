import { createContext, useContext, useEffect, useRef, useState } from "react";
import { ApiError, request } from "./api";
import { userMessage } from "./api-errors.mjs";

export const SignalActivity = createContext(true);

export function useSignalRead<T>(url: string | null, pollMs = 0) {
  const active = useContext(SignalActivity);
  const [result, setResult] = useState<{ url: string; data: T | null; error: string } | null>(null);
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    if (!url || !active) return;
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    async function load(path: string) {
      try {
        const data = await request<T>(path, { signal: controller.signal });
        if (!controller.signal.aborted) setResult({ url: path, data, error: "" });
      } catch (cause) {
        if (!controller.signal.aborted) {
          setResult(previous => ({ url: path, data: !(cause instanceof ApiError && [401, 403].includes(cause.status)) && previous?.url === path ? previous.data : null, error: userMessage(cause) }));
        }
      } finally {
        if (!controller.signal.aborted && pollMs) timer = setTimeout(() => void load(path), pollMs);
      }
    }
    void load(url);
    return () => { controller.abort(); clearTimeout(timer); };
  }, [url, attempt, pollMs, active]);

  const data = result?.url === url ? result.data : null;
  const error = result?.url === url ? result.error : "";
  return { data, error, loading: !!url && !data && !error, refresh: () => setAttempt(value => value + 1) };
}

type Collection = "items" | "spans";
type Page<T> = Partial<Record<Collection, T[]>> & { next_cursor?: string | null };

export function useSignalPages<T>(url: string | null, collection: Collection = "items") {
  const active = useContext(SignalActivity);
  const first = useSignalRead<Page<T>>(url);
  const [more, setMore] = useState<{ first: Page<T>; items: T[]; cursor: string | null; error: string } | null>(null);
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
    const state = { first: first.data, items: current?.items ?? [], cursor, error: "" };
    setMore(state);
    try {
      const page = await request<Page<T>>(`${url}${url.includes("?") ? "&" : "?"}cursor=${encodeURIComponent(cursor)}`, { signal: controller.signal });
      if (!controller.signal.aborted) setMore({ ...state, items: [...state.items, ...(page[collection] ?? [])], cursor: page.next_cursor ?? null });
    } catch (cause) {
      if (!controller.signal.aborted) setMore({ ...state, error: userMessage(cause) });
    } finally {
      if (pending.current === controller) {
        pending.current = null;
        setLoadingMore(false);
      }
    }
  }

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
