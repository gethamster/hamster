import { useState } from "react";

/** Keep a panel's selected snapshot across refresh without changing shared content. */
export function useVersionSelection(identity: string, fallback = "latest"): [string, (value: string) => void] {
  const key = `foundry:version:${identity}`;
  const read = () => {
    try { return window.sessionStorage.getItem(key) || fallback; }
    catch { return fallback; }
  };
  const [selection, setSelection] = useState(() => ({key, value: read()}));
  const value = selection.key === key ? selection.value : read();
  return [value, next => {
    setSelection({key, value: next});
    try { window.sessionStorage.setItem(key, next); }
    catch { /* The in-memory choice still works when storage is unavailable. */ }
  }];
}
