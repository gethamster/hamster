import { apiSession } from "../api";
import { useEffect, useLayoutEffect, useRef, useState } from "react";

type ViewState = {
  view: string;
  draft: string;
  scroll: number;
  recordId?: string;
};
const sessions = new Map<string, ViewState>();

/** Keep a conversation's UI position independent from its ancestors and siblings. */
export function useThreadViewState<T extends string>(
  id: string,
  initialView: T,
) {
  const scopedId = `${apiSession()?.user.id || "anonymous"}:${id}`;
  const key = `foundry-thread-view:${scopedId}`;
  const [initial] = useState<ViewState>(() => {
    if (sessions.has(scopedId)) return sessions.get(scopedId)!;
    try {
      const stored = JSON.parse(sessionStorage.getItem(key) || "null");
      if (
        stored &&
        typeof stored.view === "string" &&
        typeof stored.draft === "string" &&
        Number.isFinite(stored.scroll)
      )
        return stored;
    } catch {
      /* UI state is optional; conversation data is stored separately. */
    }
    return { view: initialView, draft: "", scroll: 0 };
  });
  const [view, setView] = useState<T>(initial.view as T);
  const [draft, setDraft] = useState(initial.draft);
  const [recordId, setRecordId] = useState<string | undefined>(
    initial.recordId,
  );
  const scrollRef = useRef<HTMLDivElement>(null);
  const latest = useRef({ view, draft, recordId, scroll: initial.scroll });
  latest.current = { ...latest.current, view, draft, recordId };
  useLayoutEffect(() => {
    const element = scrollRef.current;
    if (element) element.scrollTop = initial.scroll;
    const remember = () => {
      latest.current.scroll = element?.scrollTop || 0;
    };
    element?.addEventListener("scroll", remember);
    return () => element?.removeEventListener("scroll", remember);
  }, [initial.scroll]);
  useEffect(() => {
    const save = () => {
      sessions.set(scopedId, { ...latest.current });
      try {
        sessionStorage.setItem(key, JSON.stringify(latest.current));
      } catch {
        /* Retain in memory when storage is unavailable. */
      }
    };
    save();
    window.addEventListener("pagehide", save);
    return () => {
      save();
      window.removeEventListener("pagehide", save);
    };
  }, [id, key, view, draft, recordId]);
  return { view, setView, draft, setDraft, scrollRef, recordId, setRecordId };
}
