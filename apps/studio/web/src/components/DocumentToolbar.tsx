import type { ComponentProps } from "react";
import { FileText, X } from "lucide-react";
import { PanelActions } from "./PanelActions";
import "./document-toolbar.css";

type Actions = ComponentProps<typeof PanelActions>["items"];
export function DocumentToolbar({ onDocument, onClose, documentActive = true, leading = [], trailing = [] }: {
  onDocument: () => void; onClose: () => void; documentActive?: boolean; leading?: Actions; trailing?: Actions;
}) {
  return <div className="docked-page-heading document-toolbar">
    <PanelActions muted ariaLabel="Document views" items={[{ label: "Document", icon: FileText, active: documentActive, onClick: onDocument }, ...leading]} />
    <div className="panel-toolbar-actions">
      <PanelActions muted ariaLabel="Document tools" items={[...trailing, { label: "Close knowledge", icon: X, onClick: onClose }]} />
    </div>
  </div>;
}
