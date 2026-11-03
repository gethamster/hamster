import "./compact-controls.css";
import type { ReactNode } from "react";
import { PageTabs } from "./PageTabs";
import { PillPicker, type PillPickerProps } from "./PillPicker";
import { FilterPill, type FilterPillProps } from "./FilterPill";
import "./list-panel.css";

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

export function ListToolbar({ filters, tabs, pickers, search, actions }: ListToolbarProps) {
  return <div className="list-toolbar-container"><div className="compact-controls list-panel-toolbar">
    {search}
    {(filters?.length || tabs || pickers?.length) ? <div className="list-panel-filters">
      {filters?.map(filter => <FilterPill key={filter.ariaLabel} {...filter} />)}
      {tabs && <PageTabs {...tabs} />}
      {pickers?.map(picker => <PillPicker key={picker.ariaLabel} {...picker} />)}
    </div> : null}
    {actions && <div className="list-panel-tools">{actions}</div>}
  </div></div>;
}
