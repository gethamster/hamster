import { AppWindow, ExternalLink } from "lucide-react";
import { Button } from "@/components/ui/button";
import type { PreviewLineValue } from "./preview-line.mjs";
import "./preview-line.css";

/** One timeline card for an app the thread's sandbox serves; it opens in a new tab. */
export function PreviewLine({ line }: { line: PreviewLineValue }) {
  return (
    <div className="preview-line" data-active={line.href ? "true" : "false"}>
      <AppWindow size={16} aria-hidden="true" />
      <span className="preview-line-label">{line.label}</span>
      {line.href && (
        <Button nativeButton={false} variant="outline" size="sm"
          render={<a href={line.href} target="_blank" rel="noopener noreferrer" />}>
          Open preview
          <ExternalLink size={14} aria-hidden="true" />
        </Button>
      )}
    </div>
  );
}
