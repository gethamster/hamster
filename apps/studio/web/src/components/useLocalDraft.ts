import { apiSession } from "../api";
import { useCallback, useEffect, useSyncExternalStore } from "react";
import { draftKey, draftValue, createDraftStore } from "../local-drafts.mjs";
import { useActionFeedback } from "./ActionFeedback";

const drafts = createDraftStore(() => window.localStorage);

/** Action-specific drafts survive navigation and stay shared between panels. */
export function useLocalDraft(identity: string[], fallback = ""): [string, (value: string) => void, () => void] {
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
  const save = (value: string) => {
    try { drafts.set(key,value); }
    catch { feedback("Your draft could not be saved on this device."); }
  };
  const clear = () => {
    try { drafts.clear(key); }
    catch { feedback("The saved draft could not be cleared on this device."); }
  };
  return [draftValue(draft,fallback),save,clear];
}
