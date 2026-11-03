import { ListToolbar, type ListToolbarProps } from "./ListToolbar";
import type { ComponentProps, ReactNode } from "react";
import { PageContent } from "./PageContent";
import { PageHeader } from "./PageHeader";
import "./list-panel.css";

type ListPanelProps = Omit<ComponentProps<typeof PageHeader>, "children"> & Pick<ListToolbarProps, "filters" | "pickers" | "search"> & {
  toolbarActions?: ReactNode;
  children: ReactNode;
  className?: string;
};

export function ListPanel({ toolbarActions, filters, pickers, search, children, className = "", ...header }: ListPanelProps) {
  return (
    <PageContent className={`list-panel ${className}`} aria-label={header.title}>
      <PageHeader {...header} />
      {(filters || pickers?.length || search || toolbarActions) && (
        <ListToolbar filters={filters} pickers={pickers} search={search} actions={toolbarActions} />
      )}
      <div className="list-panel-items">{children}</div>
    </PageContent>
  );
}
