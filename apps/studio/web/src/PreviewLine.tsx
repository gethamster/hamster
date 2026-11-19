import { useRef } from "react";
import { AppWindow } from "lucide-react";
import { Button } from "@/components/ui/button";
import { post } from "./api";
import type { PreviewLineValue } from "./preview-line.mjs";
import "./timeline-card.css";
import "./preview-line.css";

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
    <div className="timeline-card preview-line" data-active={line.active ? "true" : "false"}>
      <AppWindow size={16} aria-hidden="true" className="timeline-card-icon" />
      <span className="timeline-card-label">{line.label}</span>
      {line.href && (
        <Button nativeButton={false} variant="outline" size="sm"
          render={<a href={line.href} target="_blank" rel="noopener noreferrer" onPointerEnter={wake} onFocus={wake} />}>
          Open preview
        </Button>
      )}
    </div>
  );
}
