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
  /** Controls that keep their place at the start of the row, before the filters. */
  leading?: ReactNode;
  actions?: ReactNode;
};

/** A list page's one control row: search shrinks beside the filter pills, with display actions at the end.
 * `list-panel-toolbar`, `list-panel-filters` and `list-panel-tools` are hooks for pages that adjust the row. */
export function ListToolbar({ filters, tabs, pickers, search, leading, actions }: ListToolbarProps) {
  return <div className="list-toolbar-container @container/list-toolbar">
    <div className="compact-controls list-panel-toolbar mb-4 flex flex-wrap items-start gap-2">
      {search && <div className="flex w-60 min-w-24 shrink @max-2xl/list-toolbar:w-32 @max-lg/list-toolbar:w-full [&_.search-input]:w-full">{search}</div>}
      {(leading || filters?.length || tabs || pickers?.length) ? <div className="list-panel-filters flex min-w-min flex-1 basis-0 flex-wrap @max-lg/list-toolbar:contents items-center gap-2 [&_.page-tabs]:m-0 [&>*]:min-w-0 [&>*]:shrink [&_.filter-pill-summary]:truncate">
        {leading}
        {filters?.map(filter => <FilterPill key={filter.ariaLabel} {...filter} />)}
        {tabs && <PageTabs {...tabs} />}
        {pickers?.map(picker => <PillPicker key={picker.ariaLabel} {...picker} />)}
      </div> : null}
      {actions && <div className="list-panel-tools ml-auto flex min-w-0 shrink-0 items-center gap-2">{actions}</div>}
    </div>
  </div>;
}
