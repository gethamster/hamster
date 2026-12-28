// Adapted from Studio packages/ui/src/hamster/filter-pill.tsx, using our Base UI controls.
import { Select } from "@base-ui/react/select";
import { Check, ChevronDown } from "lucide-react";
import { Button } from "./ui/button";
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
  disabled?: boolean;
};
const all = "__all__";

export function FilterPill({ values, options, onChange, singularLabel, pluralLabel, ariaLabel, multiple = true, disabled }: FilterPillProps) {
  const allLabel = `All ${pluralLabel.toLowerCase()}`;
  const chosen = options.find(option => option.value === values[0])?.label;
  const summary = values.length === 0 ? (multiple ? allLabel : singularLabel) : values.length === 1
    ? chosen ? `${singularLabel}: ${chosen}` : singularLabel
    : `${values.length} ${pluralLabel.toLowerCase()}`;
  const label = (value: string) => value === all ? allLabel : options.find(option => option.value === value)?.label ?? value;
  const items = [...(multiple ? [{ value: all, label: allLabel }] : []), ...options];
  return <Select.Root multiple={multiple} disabled={disabled} items={items}
    value={multiple ? (values.length ? values : [all]) : values[0] ?? null}
    onValueChange={next => {
      if (!multiple) { if (typeof next === "string") onChange([next]); return; }
      const selected = Array.isArray(next) ? next : [];
      onChange(values.length && selected.includes(all) ? [] : selected.filter(value => value !== all));
    }}>
    <Select.Trigger aria-label={ariaLabel} title={summary} className="filter-pill-trigger" render={<Button variant={values.length ? "secondary" : "outline"} size="sm" />}>
      <span className="filter-pill-summary">{summary}</span><ChevronDown size={14} aria-hidden="true" />
    </Select.Trigger>
    <Select.Portal><Select.Positioner alignItemWithTrigger={false} align="start" sideOffset={4} collisionPadding={16} className="filter-pill-positioner">
      <Select.Popup className="filter-pill-popup" aria-label={ariaLabel}>
        <Select.List>
          {items.map(item => <Select.Item key={item.value} value={item.value} className="overlay-item filter-pill-option">
            <span className="overlay-item-check"><Select.ItemIndicator><Check size={14} /></Select.ItemIndicator></span>
            <Select.ItemText className="overlay-item-label">{label(item.value)}</Select.ItemText>
          </Select.Item>)}
        </Select.List>
      </Select.Popup>
    </Select.Positioner></Select.Portal>
  </Select.Root>;
}
