import type { ComponentProps, ReactNode } from "react";
import { PageContent } from "./PageContent";
import { PageHeader } from "./PageHeader";
import "./list-panel.css";

type ListPanelProps = Omit<ComponentProps<typeof PageHeader>, "children"> & {
  toolbarAlign?: "left" | "right";
  filters?: ReactNode;
  search?: ReactNode;
  children: ReactNode;
  className?: string;
};

export function ListPanel({ toolbarAlign = "left", filters, search, children, className = "", ...header }: ListPanelProps) {
  return (
    <PageContent className={`list-panel ${className}`} aria-label={header.title}>
      <PageHeader {...header} />
      {(filters || search) && (
        <div className={`list-panel-toolbar list-panel-toolbar-${toolbarAlign}`}>
          {toolbarAlign === "right" ? <>{search}{filters}</> : <>{filters}{search}</>}
        </div>
      )}
      <div className="list-panel-items">{children}</div>
    </PageContent>
  );
}
