import { useSyncExternalStore } from "react";
import { LIST_LAYOUT_KEY, readListLayout, saveListLayout } from "../list-preferences.mjs";
import { useActionFeedback } from "./ActionFeedback";
type Layout = "grid" | "list" | "cloud";
const eventName = "foundry:list-layout";
function storage() { try { return window.localStorage; } catch { return undefined; } }
const snapshot = () => readListLayout(storage()) as Layout;
function subscribe(notify: () => void) {
  const changed = (event: StorageEvent) => { if (event.key === LIST_LAYOUT_KEY || event.key === null) notify(); };
  window.addEventListener(eventName, notify);
  window.addEventListener("storage", changed);
  return () => { window.removeEventListener(eventName, notify); window.removeEventListener("storage", changed); };
}
export function useListLayout() {
  const value = useSyncExternalStore(subscribe, snapshot, () => "cloud" as Layout);
  const feedback = useActionFeedback();
  const setValue = (next: Layout) => {
    if (!saveListLayout(storage(), next)) { feedback("Your display preference could not be saved."); return; }
    window.dispatchEvent(new Event(eventName));
  };
  return [value, setValue] as const;
}
