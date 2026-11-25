import { ListToolbar, type ListToolbarProps } from "./ListToolbar";
import type { ComponentProps, ReactNode } from "react";
import { cn } from "cn";
import { PageContent } from "./PageContent";
import { PageHeader } from "./PageHeader";

type ListPanelProps = Omit<ComponentProps<typeof PageHeader>, "children"> & Pick<ListToolbarProps, "filters" | "tabs" | "pickers" | "search"> & {
  toolbarActions?: ReactNode;
  children: ReactNode;
  className?: string;
};

/** A list page: its header and toolbar stay put and only the content under them scrolls. It fills the height it is
 * given (the page card or a pane), and its content is the scroll region a shared `Table` keeps its header row at the
 * top of. `list-panel` and `list-panel-items` are hooks for pages that adjust the layout. */
export function ListPanel({ toolbarActions, filters, tabs, pickers, search, children, className = "", ...header }: ListPanelProps) {
  return (
    <PageContent fill className={cn("list-panel flex min-h-0 flex-1 flex-col", className)} aria-label={header.title}>
      <PageHeader {...header} />
      {(filters || tabs || pickers?.length || search || toolbarActions) && (
        <ListToolbar filters={filters} tabs={tabs} pickers={pickers} search={search} actions={toolbarActions} />
      )}
      {/* The inline bleed keeps row focus rings and full-width rows inside the scroll region's clip. */}
      <div className="list-panel-items -mx-2 flex min-h-0 min-w-0 flex-1 flex-col overflow-auto px-2" data-scroll-region="">{children}</div>
    </PageContent>
  );
}
