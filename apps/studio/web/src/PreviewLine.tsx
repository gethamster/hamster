import { useRef } from "react";
import { AppWindow } from "lucide-react";
import { Button } from "@/components/ui/button";
import { post } from "./api";
import type { PreviewLineValue } from "./preview-line.mjs";
import { cn } from "cn";

/** One timeline card for an app the thread's sandbox serves; it opens in a new tab, so the thread stays open. */
export function PreviewLine({ line }: { line: PreviewLineValue }) {
  const woken = useRef(false);
  // Pointing at the link starts a sleeping sandbox before the click. The open page
  // resolves and waits on its own, so a failed early wake changes nothing.
  const wake = () => {
    if (!line.wake || woken.current) return;
    woken.current = true;
    post(line.wake, {}).catch(() => { woken.current = false; });
  };
  return (
    <div className={cn("preview-line my-4 flex items-center gap-3 rounded-xl border bg-surface-panel py-2 pr-2 pl-3 text-xs",
      !line.active && "border-dashed bg-transparent text-secondary-foreground")} data-active={line.active ? "true" : "false"}>
      <AppWindow aria-hidden="true" className="size-4 shrink-0 text-secondary-foreground" />
      <span className="min-w-0 flex-1 wrap-anywhere">{line.label}</span>
      {line.href && (
        <Button nativeButton={false} variant="outline" size="sm"
          render={<a href={line.href} target="_blank" rel="noopener noreferrer" onPointerEnter={wake} onFocus={wake} />}>
          Open preview
        </Button>
      )}
    </div>
  );
}
