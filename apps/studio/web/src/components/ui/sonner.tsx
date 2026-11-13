import { Toaster as Sonner, toast } from "sonner";
import { useAppearanceMode } from "@/useAppearanceMode";

function Toaster() {
  const theme = useAppearanceMode();
  return (
    <Sonner
      theme={theme}
      position="bottom-right"
      gap={8}
      // Sonner's own bottom offsets (24 px, 16 px under 600 px) unless the variables are set:
      // a docked chat composer lifts toasts above itself by its measured height (components/toast-lift.ts).
      offset={{ bottom: "var(--toast-offset-bottom, 24px)" }}
      mobileOffset={{ bottom: "var(--toast-mobile-offset-bottom, 16px)" }}
      // sonner injects its stylesheet outside the cascade layers: a utility applies only where sonner
      // sets nothing (the action's line height) or when marked important.
      toastOptions={{ classNames: { toast: "bg-card! text-card-foreground! border-border! rounded-xl!", actionButton: "leading-4" } }}
    />
  );
}

export { Toaster, toast };
