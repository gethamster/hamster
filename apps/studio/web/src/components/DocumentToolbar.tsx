import type { ComponentProps } from "react";
import { cn } from "cn";
import { FileText, X, type LucideIcon } from "lucide-react";
import { PanelActions } from "./PanelActions";
import "./document-toolbar.css";

type Actions = ComponentProps<typeof PanelActions>["items"];
export function DocumentToolbar({ onDocument, onClose, documentActive = true, leading = [], trailing = [], documentLabel = "Document", documentIcon = FileText, closeLabel = "Close knowledge", docked = true }: {
  onDocument: () => void; onClose: () => void; documentActive?: boolean; leading?: Actions; trailing?: Actions;
  /** Docked headings offset their pane inset; nested scroll areas keep the toolbar in flow. */
  docked?: boolean;
  documentLabel?: string; documentIcon?: LucideIcon; closeLabel?: string;
}) {
  return <div className={cn("document-toolbar", docked ? "docked-page-heading" : "flex items-center justify-between gap-1")}>
    <PanelActions muted ariaLabel={`${documentLabel} views`} items={[{ label: documentLabel, icon: documentIcon, active: documentActive, onClick: onDocument }, ...leading]} />
    <div className="panel-toolbar-actions">
      <PanelActions muted ariaLabel={`${documentLabel} tools`} items={[...trailing, { label: closeLabel, icon: X, onClick: onClose }]} />
    </div>
  </div>;
}
