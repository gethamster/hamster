// Adapted from Studio packages/ui/src/hamster/filter-pill.tsx, using our Base UI controls.
import { useState } from "react";
import { Combobox } from "@base-ui/react/combobox";
import { Check, ChevronDown } from "lucide-react";
import { Button } from "./ui/button";
import { SearchInput } from "./SearchInput";
import "./overlay.css";
import "./filter-pill.css";

export type FilterPillProps = {
  values: string[];
  options: { value: string; label: string }[];
  onChange: (values: string[]) => void;
  singularLabel: string;
  pluralLabel: string;
  ariaLabel: string;
  multiple?: boolean;
};
const all = "__all__";

export function FilterPill({ values, options, onChange, singularLabel, pluralLabel, ariaLabel, multiple = true }: FilterPillProps) {
  const [search, setSearch] = useState("");
  const allLabel = `All ${pluralLabel.toLowerCase()}`;
  const summary = values.length === 0 ? (multiple ? allLabel : singularLabel) : values.length === 1
    ? options.find(option => option.value === values[0])?.label ?? singularLabel
    : `${values.length} ${pluralLabel.toLowerCase()}`;
  const label = (value: string) => value === all ? allLabel : options.find(option => option.value === value)?.label ?? value;
  return <Combobox.Root multiple={multiple} items={[...(multiple ? [all] : []), ...options.map(option => option.value)]}
    value={multiple ? (values.length ? values : [all]) : values[0] ?? null} inputValue={search} onInputValueChange={setSearch}
    itemToStringLabel={label} onOpenChange={open => { if (!open) setSearch(""); }}
    onValueChange={next => {
      if (!multiple) { if (typeof next === "string") onChange([next]); return; }
      const selected = Array.isArray(next) ? next : [];
      onChange(values.length && selected.includes(all) ? [] : selected.filter(value => value !== all));
    }}>
    <Combobox.Trigger aria-label={ariaLabel} className="filter-pill-trigger" render={<Button variant="outline" size="sm" />}>
      <span className="filter-pill-summary">{summary}</span><ChevronDown size={14} aria-hidden="true" />
    </Combobox.Trigger>
    <Combobox.Portal><Combobox.Positioner align="start" sideOffset={4} collisionPadding={16} className="filter-pill-positioner">
      <Combobox.Popup className="filter-pill-popup" aria-label={ariaLabel}>
        <SearchInput label={`Search ${pluralLabel.toLowerCase()}`} value={search} onChange={setSearch}
          renderInput={props => <Combobox.Input {...props} />} />
        <Combobox.Empty className="filter-pill-empty">No results</Combobox.Empty>
        <Combobox.List>
          {(item: string) => <Combobox.Item key={item} value={item} className="overlay-item filter-pill-option">
            <span className="overlay-item-check"><Combobox.ItemIndicator><Check size={14} /></Combobox.ItemIndicator></span>
            {label(item)}
          </Combobox.Item>}
        </Combobox.List>
      </Combobox.Popup>
    </Combobox.Positioner></Combobox.Portal>
  </Combobox.Root>;
}
