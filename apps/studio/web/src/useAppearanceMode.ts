import { useSyncExternalStore } from "react";
import { APPEARANCE_EVENT, readAppearance, storageFor } from "./appearance.mjs";

type AppearanceMode = "system" | "light" | "dark";

// The selection event carries the chosen mode even when the browser could not store it.
let selected: AppearanceMode | undefined;

function subscribe(notify: () => void) {
  const change = (event: Event) => {
    selected = (event as CustomEvent<AppearanceMode>).detail;
    notify();
  };
  window.addEventListener(APPEARANCE_EVENT, change);
  return () => window.removeEventListener(APPEARANCE_EVENT, change);
}

function snapshot() {
  return selected ?? readAppearance(storageFor(window)) as AppearanceMode;
}

/** The selected appearance mode, following every selection. */
export function useAppearanceMode() {
  return useSyncExternalStore(subscribe, snapshot, (): AppearanceMode => "system");
}
