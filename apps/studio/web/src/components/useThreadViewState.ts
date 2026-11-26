import { apiSession } from "../api";
import { keptFiles } from "../attachments.mjs";
import type { MessageAttachment } from "./MessageAttachments";
import { useEffect, useRef, useState } from "react";

type ViewState = {
  view: string;
  draft: string;
  recordId?: string;
  /** The draft's finished uploads: the server's references, as the composer holds them. */
  files?: MessageAttachment[];
};
const sessions = new Map<string, ViewState>();

/** Keep a conversation's view, draft and open record independent from its ancestors and siblings.
 * Its scroll position is not kept: a conversation always opens at its latest (`useFollowLatest`). */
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
        typeof stored.draft === "string"
      )
        return { ...stored, files: keptFiles(stored.files) };
    } catch {
      /* UI state is optional; conversation data is stored separately. */
    }
    return { view: initialView, draft: "" };
  });
  const [view, setView] = useState<T>(initial.view as T);
  const [draft, setDraft] = useState(initial.draft);
  const [recordId, setRecordId] = useState<string | undefined>(
    initial.recordId,
  );
  const scrollRef = useRef<HTMLDivElement>(null);
  const latest = useRef({ view, draft, recordId, files: initial.files });
  latest.current = { ...latest.current, view, draft, recordId };
  useEffect(() => {
    const save = () => {
      const state = latest.current;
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
