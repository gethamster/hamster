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
  return <div className="compact-controls list-panel-toolbar">
    {search}
    {filters?.map(filter => <FilterPill key={filter.ariaLabel} {...filter} />)}
    {tabs && <PageTabs {...tabs} />}
    {(pickers?.length || actions) && <div className="list-panel-tools">
      {pickers?.map(picker => <PillPicker key={picker.ariaLabel} {...picker} />)}
      {actions}
    </div>}
  </div>;
}
