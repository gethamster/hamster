import { ListToolbar, type ListToolbarProps } from "./ListToolbar";
import type { ComponentProps, ReactNode } from "react";
import { PageContent } from "./PageContent";
import { PageHeader } from "./PageHeader";
import "./list-panel.css";

type ListPanelProps = Omit<ComponentProps<typeof PageHeader>, "children"> & Pick<ListToolbarProps, "filters" | "tabs" | "pickers" | "search"> & {
  toolbarActions?: ReactNode;
  children: ReactNode;
  className?: string;
};

export function ListPanel({ toolbarActions, filters, tabs, pickers, search, children, className = "", ...header }: ListPanelProps) {
  return (
    <PageContent className={`list-panel ${className}`} aria-label={header.title}>
      <PageHeader {...header} />
      {(filters || tabs || pickers?.length || search || toolbarActions) && (
        <ListToolbar filters={filters} tabs={tabs} pickers={pickers} search={search} actions={toolbarActions} />
      )}
      <div className="list-panel-items">{children}</div>
    </PageContent>
  );
}
