import { useState, type RefObject, type ReactNode } from "react";
import { Select } from "@base-ui/react/select";
import { Combobox } from "@base-ui/react/combobox";
import { Check, ChevronDown } from "lucide-react";
import { Button } from "@/components/ui/button";
import { SearchInput } from "./SearchInput";
import "./overlay.css";
import "./pill-picker.css";

export type PillPickerProps = {
  value?: string;
  defaultValue?: string;
  onChange?: (value: string) => void;
  options: { value: string; label: string; disabled?: boolean }[];
  ariaLabel: string;
  disabled?: boolean;
  autoFocus?: boolean;
  name?: string;
  form?: string;
  id?: string;
  required?: boolean;
  placeholder?: string;
  variant?: "compact" | "field" | "ghost";
  searchable?: boolean;
  compactIcon?: ReactNode;
  portalContainer?: HTMLElement | RefObject<HTMLElement | null> | null;
};

export function PillPicker({ value, defaultValue, onChange, options, ariaLabel, disabled = false, autoFocus, portalContainer,
  name, form, id, required, placeholder, variant = "compact", searchable = false, compactIcon }: PillPickerProps) {
  const field = variant === "field";
  if (searchable) return <SearchablePillPicker {...{value,defaultValue,onChange,options,ariaLabel,disabled,autoFocus,portalContainer,name,form,id,required,placeholder,variant}} />;
  return (
    <Select.Root value={value} defaultValue={defaultValue} items={options} disabled={disabled}
      name={name} form={form} id={id} required={required}
      onValueChange={(next) => { if (next !== null) onChange?.(next); }}>
      <Select.Trigger className={`pill-picker-trigger${field ? " pill-picker-field" : ""}${compactIcon ? " pill-picker-icon" : ""}`} aria-label={ariaLabel} title={compactIcon ? ariaLabel : undefined} autoFocus={autoFocus}
        render={<Button size="sm" variant={field ? "outline" : variant === "ghost" ? "ghost" : "secondary"} />}>
        <Select.Value placeholder={placeholder} className={compactIcon ? "sr-only" : undefined} />
        <Select.Icon>{compactIcon || <ChevronDown size={14} />}</Select.Icon>
      </Select.Trigger>
      <Select.Portal container={portalContainer}>
        <Select.Positioner alignItemWithTrigger={false} align="start" sideOffset={4} collisionPadding={16} className={`pill-picker-positioner${field ? " pill-picker-field-positioner" : ""}`}>
          <Select.Popup className={`pill-picker-popup${field ? " pill-picker-field-popup" : ""}`} aria-label={ariaLabel}>
            <Select.List className="pill-picker-list">
              {options.map((option) => (
                <Select.Item key={option.value} value={option.value} disabled={option.disabled} className="overlay-item pill-picker-option">
                  <Select.ItemText>{option.label}</Select.ItemText>
                  <Select.ItemIndicator><Check size={14} /></Select.ItemIndicator>
                </Select.Item>
              ))}
            </Select.List>
          </Select.Popup>
        </Select.Positioner>
      </Select.Portal>
    </Select.Root>
  );
}

function SearchablePillPicker({value,defaultValue,onChange,options,ariaLabel,disabled,autoFocus,portalContainer,name,form,id,required,placeholder,variant}: PillPickerProps) {
  const field = variant === "field";
  const [search, setSearch] = useState("");
  const label = (item: string) => options.find(option=>option.value===item)?.label ?? item;
  return <Combobox.Root inputValue={search} onInputValueChange={setSearch} onOpenChange={open => { if (!open) setSearch(""); }} items={options.map(option=>option.value)} value={value} defaultValue={defaultValue}
    itemToStringLabel={label} disabled={disabled} name={name} form={form} id={id} required={required}
    onValueChange={next=>{if(next!==null)onChange?.(next);}}>
    <Combobox.Trigger className={`pill-picker-trigger${field ? " pill-picker-field" : ""}`} aria-label={ariaLabel} autoFocus={autoFocus}
      render={<Button type="button" size="sm" variant={field ? "outline" : "secondary"} />}>
      <Combobox.Value placeholder={placeholder}/><Combobox.Icon><ChevronDown size={14}/></Combobox.Icon>
    </Combobox.Trigger>
    <Combobox.Portal container={portalContainer}>
      <Combobox.Positioner align="start" sideOffset={4} collisionPadding={16} className={`pill-picker-positioner${field ? " pill-picker-field-positioner" : ""}`}>
        <Combobox.Popup className="pill-picker-popup" aria-label={ariaLabel}>
          <SearchInput label={`Search ${ariaLabel.toLowerCase()}`} value={search} onChange={setSearch} renderInput={props => <Combobox.Input {...props} />} />
          <Combobox.Empty className="pill-picker-empty">No matching models</Combobox.Empty>
          <Combobox.List className="pill-picker-list">
            {(item: string)=><Combobox.Item key={item} value={item} disabled={options.find(option=>option.value===item)?.disabled} className="overlay-item pill-picker-option">{label(item)}<Combobox.ItemIndicator><Check size={14}/></Combobox.ItemIndicator></Combobox.Item>}
          </Combobox.List>
        </Combobox.Popup>
      </Combobox.Positioner>
    </Combobox.Portal>
  </Combobox.Root>;
}
