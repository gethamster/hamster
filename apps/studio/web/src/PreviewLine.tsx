import { useRef } from "react";
import { AppWindow } from "lucide-react";
import { Button } from "@/components/ui/button";
import { post } from "./api";
import type { PreviewLineValue } from "./preview-line.mjs";
import { TimelineRow } from "./components/TimelineRail";

/** One timeline row for an app the thread's sandbox serves; it opens in a new tab, so the thread stays open. */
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
    <TimelineRow icon={<AppWindow aria-hidden="true" />} system={!line.active} className="preview-line" data-active={line.active ? "true" : "false"}>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
        <span className="min-w-0 wrap-anywhere">{line.label}</span>
        {line.href && (
          <Button nativeButton={false} variant="outline" size="sm"
            render={<a href={line.href} target="_blank" rel="noopener noreferrer" onPointerEnter={wake} onFocus={wake} />}>
            Open preview
          </Button>
        )}
      </div>
    </TimelineRow>
  );
}
