import "./compact-controls.css";
import type { ReactNode } from "react";
import "./list-panel.css";

export function ListToolbar({ filters, search, actions, align = "right", searchPosition = "end" }: {
  filters?: ReactNode;
  search?: ReactNode;
  actions?: ReactNode;
  align?: "left" | "right";
  searchPosition?: "start" | "end";
}) {
  return <div className={`compact-controls list-panel-toolbar list-panel-toolbar-${align}`}>
    {searchPosition === "start" && search}
    {filters}
    <div className="list-panel-tools">{searchPosition === "end" && search}{actions}</div>
  </div>;
}
