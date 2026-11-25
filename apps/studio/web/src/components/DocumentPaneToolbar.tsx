import type { ComponentProps } from "react";
import { cn } from "cn";
import { PanelContentHeader } from "./PanelContentHeader";

/** Documents and reviews share one compact toolbar, keeping their tabs and closing actions aligned. */
export function DocumentPaneToolbar({ className, ...header }: ComponentProps<typeof PanelContentHeader> & { className?: string }) {
  return <div className={cn("document-pane-toolbar @container/document-toolbar shrink-0", className)}>
    <PanelContentHeader {...header} />
  </div>;
}
