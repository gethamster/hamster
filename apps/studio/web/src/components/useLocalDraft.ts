import { apiSession } from "../api";
import { useCallback, useEffect, useSyncExternalStore } from "react";
import { draftKey, draftValue, createDraftStore } from "../local-drafts.mjs";
import { useActionFeedback } from "./ActionFeedback";

const drafts = createDraftStore(() => window.localStorage);

/** Action-specific drafts survive navigation and stay shared between panels. */
export function useLocalDraft(identity: string[], fallback = ""): [string, (value: string) => void, () => void, (identity: string[]) => void] {
  const key = draftKey([apiSession()?.user.id || "anonymous", ...identity]);
  const feedback = useActionFeedback();
  const subscribe = useCallback((listener: () => void) => drafts.subscribe(key,listener),[key]);
  const snapshot = useCallback(() => drafts.get(key),[key]);
  const draft = useSyncExternalStore(subscribe,snapshot,() => null);
  useEffect(() => {
    const refresh = (event: StorageEvent) => {
      if (event.key === null || event.key === key) drafts.refresh(event.key);
    };
    window.addEventListener("storage",refresh);
    return () => window.removeEventListener("storage",refresh);
  },[key]);
  const saveAt = (destination: string, value: string) => {
    try { drafts.set(destination,value); }
    catch { feedback("Your draft could not be saved on this device."); }
  };
  const clear = () => {
    try { drafts.clear(key); }
    catch { feedback("The saved draft could not be cleared on this device."); }
  };
  const save = (value: string) => saveAt(key,value);
  const copyTo = (identity: string[]) => saveAt(
    draftKey([apiSession()?.user.id || "anonymous", ...identity]),draftValue(draft,fallback),
  );
  return [draftValue(draft,fallback),save,clear,copyTo];
}
