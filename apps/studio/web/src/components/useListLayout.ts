import { useSyncExternalStore } from "react";
import { LIST_LAYOUT_KEY, readListLayout, saveListLayout } from "../list-preferences.mjs";
import { useActionFeedback } from "./ActionFeedback";
type Layout = "grid" | "list" | "cloud" | "table";
const eventName = "studio:list-layout";
function storage() { try { return window.localStorage; } catch { return undefined; } }

function subscribe(key: string, notify: () => void) {
  const changed = (event: StorageEvent) => { if (event.key === key || event.key === null) notify(); };
  window.addEventListener(eventName, notify);
  window.addEventListener("storage", changed);
  return () => { window.removeEventListener(eventName, notify); window.removeEventListener("storage", changed); };
}
export function useListLayout(key = LIST_LAYOUT_KEY, fallback: Layout = "cloud") {
  const value = useSyncExternalStore(notify => subscribe(key, notify), () => readListLayout(storage(), key, fallback) as Layout, () => fallback);
  const feedback = useActionFeedback();
  const setValue = (next: Layout) => {
    if (!saveListLayout(storage(), next, key)) { feedback("Your display preference could not be saved."); return; }
    window.dispatchEvent(new Event(eventName));
  };
  return [value, setValue] as const;
}
