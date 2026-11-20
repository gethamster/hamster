import { apiSession } from "../api";
import { keptFiles } from "../attachments.mjs";
import type { MessageAttachment } from "./MessageAttachments";
import { useEffect, useLayoutEffect, useRef, useState } from "react";

type ViewState = {
  view: string;
  draft: string;
  scroll: number;
  recordId?: string;
  /** The draft's finished uploads: the server's references, as the composer holds them. */
  files?: MessageAttachment[];
};
const sessions = new Map<string, ViewState>();
const userScrollIntents = ["wheel", "touchstart", "keydown", "pointerdown"] as const;

/** Keep a conversation's UI position independent from its ancestors and siblings. */
export function useThreadViewState<T extends string>(
  id: string,
  initialView: T,
) {
  const scopedId = `${apiSession()?.user.id || "anonymous"}:${id}`;
  const key = `studio-thread-view:${scopedId}`;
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
        return { ...stored, files: keptFiles(stored.files) };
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
  const latest = useRef({ view, draft, recordId, scroll: initial.scroll, files: initial.files });
  latest.current = { ...latest.current, view, draft, recordId };
  const pendingScroll = useRef<number | null>(null);
  const hidden = useRef(false);
  useLayoutEffect(() => {
    const element = scrollRef.current;
    if (element) element.scrollTop = initial.scroll;
    // A thread's inbox renders into the scroller after this first restore, so a short
    // thread clamps it; the effect below re-applies it until it lands, the reader scrolls,
    // or the inbox's first load has had time to arrive (after that, renders leave it alone).
    pendingScroll.current =
      element && element.scrollTop < initial.scroll - 1 ? initial.scroll : null;
    const remember = () => {
      latest.current.scroll = element?.scrollTop || 0;
    };
    const cancel = () => {
      pendingScroll.current = null;
    };
    const settle = window.setTimeout(cancel, 3000);
    element?.addEventListener("scroll", remember);
    for (const type of userScrollIntents) element?.addEventListener(type, cancel, { passive: true });
    return () => {
      window.clearTimeout(settle);
      element?.removeEventListener("scroll", remember);
      for (const type of userScrollIntents) element?.removeEventListener(type, cancel);
    };
  }, [initial.scroll]);
  useLayoutEffect(() => {
    const element = scrollRef.current;
    if (!element || pendingScroll.current === null) return;
    element.scrollTop = pendingScroll.current;
    if (element.scrollTop >= pendingScroll.current - 1) pendingScroll.current = null;
  });
  // Stacked panes hide Chat with display:none while a page is open, and WebKit drops the
  // scroller's offset then; put the reader back when it shows again.
  useLayoutEffect(() => {
    const element = scrollRef.current;
    if (!element) return;
    if (hidden.current && element.clientHeight && pendingScroll.current === null) element.scrollTop = latest.current.scroll;
    hidden.current = !element.clientHeight;
  }, [view]);
  useEffect(() => {
    const save = () => {
      // Until a clamped restore lands, the saved offset is the one still to restore.
      const state = { ...latest.current, scroll: pendingScroll.current ?? latest.current.scroll };
      sessions.set(scopedId, state);
      try {
        sessionStorage.setItem(key, JSON.stringify(state));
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
  return {
    view, setView, draft, setDraft, scrollRef, recordId, setRecordId,
    /** The draft's files when the conversation was last left. */
    initialFiles: initial.files ?? [],
    /** Keeps the draft's files with its text; saved when the conversation is left or the page hides. */
    keepFiles: (files: MessageAttachment[]) => { latest.current.files = files; },
  };
}
