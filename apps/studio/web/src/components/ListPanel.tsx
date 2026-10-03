import { ListToolbar } from "./ListToolbar";
import type { ComponentProps, ReactNode } from "react";
import { PageContent } from "./PageContent";
import { PageHeader } from "./PageHeader";
import "./list-panel.css";

type ListPanelProps = Omit<ComponentProps<typeof PageHeader>, "children"> & {
  toolbarAlign?: "left" | "right";
  toolbarActions?: ReactNode;
  filters?: ReactNode;
  search?: ReactNode;
  children: ReactNode;
  className?: string;
};

export function ListPanel({ toolbarAlign = "left", toolbarActions, filters, search, children, className = "", ...header }: ListPanelProps) {
  return (
    <PageContent className={`list-panel ${className}`} aria-label={header.title}>
      <PageHeader {...header} />
      {(filters || search || toolbarActions) && (
        <ListToolbar align={toolbarAlign} filters={filters} search={search} actions={toolbarActions} />
      )}
      <div className="list-panel-items">{children}</div>
    </PageContent>
  );
}
