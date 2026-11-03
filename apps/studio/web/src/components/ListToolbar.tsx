import "./compact-controls.css";
import type { ReactNode } from "react";
import "./list-panel.css";

export function ListToolbar({ filters, search, actions, align = "right" }: {
  filters?: ReactNode;
  search?: ReactNode;
  actions?: ReactNode;
  align?: "left" | "right";
}) {
  return <div className={`compact-controls list-panel-toolbar list-panel-toolbar-${align}`}>
    {search}
    {filters}
    <div className="list-panel-tools">{actions}</div>
  </div>;
}
