import { useSyncExternalStore, type ComponentProps } from "react";
import { Toaster as Sonner, toast } from "sonner";
import { APPEARANCE_EVENT, readAppearance } from "@/appearance.mjs";

type Theme = NonNullable<ComponentProps<typeof Sonner>["theme"]>;

// The selection event carries the chosen mode even when the browser could not store it.
let selected: Theme | undefined;

function subscribe(notify: () => void) {
  const change = (event: Event) => {
    selected = (event as CustomEvent<Theme>).detail;
    notify();
  };
  window.addEventListener(APPEARANCE_EVENT, change);
  return () => window.removeEventListener(APPEARANCE_EVENT, change);
}

function appearance(): Theme {
  if (selected) return selected;
  try { return readAppearance(window.localStorage) as Theme; } catch { return "system"; }
}

function Toaster() {
  const theme = useSyncExternalStore(subscribe, appearance, (): Theme => "system");
  return (
    <Sonner
      theme={theme}
      position="bottom-right"
      gap={8}
      // sonner injects its stylesheet outside the cascade layers: a utility applies only where sonner
      // sets nothing (the action's line height) or when marked important.
      toastOptions={{ classNames: { toast: "bg-card! text-card-foreground! border-border! rounded-xl!", actionButton: "leading-4" } }}
    />
  );
}

export { Toaster, toast };
