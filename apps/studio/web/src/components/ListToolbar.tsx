import "./compact-controls.css";
import type { ReactNode } from "react";
import { PageTabs } from "./PageTabs";
import { PillPicker, type PillPickerProps } from "./PillPicker";
import { FilterPill, type FilterPillProps } from "./FilterPill";

export type ListToolbarProps = {
  filters?: FilterPillProps[];
  tabs?: {
    ariaLabel: string;
    value: string;
    onChange: (value: string) => void;
    items: { value: string; label: string }[];
  };
  pickers?: PillPickerProps[];
  search?: ReactNode;
  actions?: ReactNode;
};

/** A list page's one control row: search, then the filter pills, then the page's display actions at the end. Below
 * 42rem of its own width the search takes a row of its own and the filters and actions share the row under it.
 * `list-panel-toolbar`, `list-panel-filters` and `list-panel-tools` are hooks for pages that adjust the row. */
export function ListToolbar({ filters, tabs, pickers, search, actions }: ListToolbarProps) {
  return <div className="list-toolbar-container @container/list-toolbar">
    <div className="compact-controls list-panel-toolbar mb-4 flex items-center gap-2 @max-2xl/list-toolbar:grid @max-2xl/list-toolbar:grid-cols-[minmax(0,1fr)_auto]">
      {search && <div className="flex w-60 shrink @max-2xl/list-toolbar:col-span-full @max-2xl/list-toolbar:w-full [&_.search-input]:w-full">{search}</div>}
      {(filters?.length || tabs || pickers?.length) ? <div className="list-panel-filters flex min-w-0 items-center gap-2 [&_.page-tabs]:m-0 [&>*]:min-w-0 [&>*]:shrink [&_.filter-pill-summary]:truncate">
        {filters?.map(filter => <FilterPill key={filter.ariaLabel} {...filter} />)}
        {tabs && <PageTabs {...tabs} />}
        {pickers?.map(picker => <PillPicker key={picker.ariaLabel} {...picker} />)}
      </div> : null}
      {actions && <div className="list-panel-tools ml-auto flex min-w-0 items-center gap-2 @max-2xl/list-toolbar:col-start-2 @max-2xl/list-toolbar:ml-0 @max-2xl/list-toolbar:self-start">{actions}</div>}
    </div>
  </div>;
}
