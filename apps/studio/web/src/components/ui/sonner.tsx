import { useSyncExternalStore } from "react";
import { Toaster as Sonner, toast } from "sonner";
import { APPEARANCE_EVENT, readAppearance } from "@/appearance.mjs";

type ToasterProps = React.ComponentProps<typeof Sonner>;
type Theme = NonNullable<ToasterProps["theme"]>;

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

const Toaster = ({ ...props }: ToasterProps) => {
  const theme = useSyncExternalStore(subscribe, appearance, (): Theme => "system");

  return (
    <Sonner
      theme={theme}
      className="toaster group"
      position="bottom-right"
      gap={8}
      toastOptions={{
        classNames: {
          toast:
            "group toast group-[.toaster]:!bg-card group-[.toaster]:!text-card-foreground group-[.toaster]:!border group-[.toaster]:!border-border group-[.toaster]:!rounded-xl group-[.toaster]:shadow-lg group-[.toaster]:py-2.5 group-[.toaster]:px-3.5 group-[.toaster]:text-[13px]",
          description:
            "group-[.toast]:text-muted-foreground group-[.toast]:text-xs",
          actionButton:
            "group-[.toast]:bg-primary group-[.toast]:text-primary-foreground group-[.toast]:text-xs group-[.toast]:h-7",
          cancelButton:
            "group-[.toast]:bg-muted group-[.toast]:text-muted-foreground group-[.toast]:text-xs group-[.toast]:h-7",
        },
      }}
      {...props}
    />
  );
};

export { Toaster, toast };
