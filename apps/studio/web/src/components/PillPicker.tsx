import { useId, useState, type Ref, type RefObject, type ReactNode } from "react";
import { Select } from "@base-ui/react/select";
import { Combobox } from "@base-ui/react/combobox";
import { Check, ChevronDown } from "lucide-react";
import { Button } from "@/components/ui/button";
import { SearchInput } from "./SearchInput";
import { overlayPositioning } from "./overlay";
import "./overlay.css";
import "./pill-picker.css";

export type PillPickerProps = {
  value?: string;
  defaultValue?: string;
  onChange?: (value: string) => void;
  /** `icon` is a decorative leading glyph shown on the option row and the trigger (non-searchable pickers). */
  /** `description` is a one-line explanation under the option's name in the open list; the trigger shows only the name. */
  options: { value: string; label: string; description?: string; disabled?: boolean; icon?: ReactNode; group?: string }[];
  ariaLabel: string;
  /** The setting's name, shown before a chosen value on the trigger ("Status: OK"). */
  label?: string;
  disabled?: boolean;
  autoFocus?: boolean;
  name?: string;
  form?: string;
  id?: string;
  required?: boolean;
  placeholder?: string;
  /** `filter` narrows a list: outlined while its value is empty, filled once it is set. */
  variant?: "compact" | "field" | "ghost" | "filter";
  searchable?: boolean;
  compactIcon?: ReactNode;
  portalContainer?: HTMLElement | RefObject<HTMLElement | null> | null;
  footerAction?: { label: string; icon?: ReactNode; onAction: () => void };
  /** The trigger, for a page that focuses the control a link names. */
  triggerRef?: Ref<HTMLButtonElement>;
};

const FOOTER_ACTION_VALUE = "__pill_picker_footer_action__";

export function PillPicker({ value, defaultValue, onChange, options, ariaLabel, label, disabled = false, autoFocus, portalContainer, triggerRef,
  name, form, id, required, placeholder, variant = "compact", searchable = false, compactIcon, footerAction }: PillPickerProps) {
  const field = variant === "field";
  const glyphs = options.some(option => option.icon);
  const describedBy = useId();
  const chosen = options.find(option => option.value === value)?.label;
  const named = label && value && chosen ? `${label}: ${chosen}` : undefined;
  // The description is announced as the option's description, so its name stays the label.
  const optionRow = (option: PillPickerProps['options'][number]) => <Select.Item key={option.value} value={option.value} disabled={option.disabled} className="overlay-item pill-picker-option"
    aria-labelledby={option.description ? `${describedBy}-${option.value}-label` : undefined}
    aria-describedby={option.description ? `${describedBy}-${option.value}` : undefined}>
    <span className="overlay-item-check"><Select.ItemIndicator><Check size={16} aria-hidden="true" /></Select.ItemIndicator></span>
    {option.icon}{option.description
      ? <span className="pill-picker-option-text"><Select.ItemText id={`${describedBy}-${option.value}-label`} className="overlay-item-label">{option.label}</Select.ItemText><span id={`${describedBy}-${option.value}`} className="pill-picker-option-description">{option.description}</span></span>
      : <Select.ItemText className="overlay-item-label">{option.label}</Select.ItemText>}
  </Select.Item>;
  const groups = [...new Set(options.map(option => option.group))];
  const grouped = options.some(option => option.group);
  if (searchable) return <SearchablePillPicker {...{value,defaultValue,onChange,options,ariaLabel,disabled,autoFocus,portalContainer,name,form,id,required,placeholder,variant}} />;
  return (
    <Select.Root value={value} defaultValue={defaultValue} items={options} disabled={disabled}
      name={name} form={form} id={id} required={required}
      onValueChange={(next) => {
        if (next === null) return;
        if (footerAction && next === FOOTER_ACTION_VALUE) {
          footerAction.onAction();
          return;
        }
        onChange?.(next);
      }}>
      <Select.Trigger ref={triggerRef} className={`pill-picker-trigger${field ? " pill-picker-field" : ""}${compactIcon ? " pill-picker-icon-only" : ""}`} aria-label={ariaLabel} title={compactIcon ? ariaLabel : named ?? chosen} autoFocus={autoFocus}
        render={<Button size="sm" variant={field || (variant === "filter" && !value) ? "outline" : variant === "ghost" ? "ghost" : "secondary"} />}>
        <Select.Value placeholder={placeholder} className={compactIcon ? "sr-only" : glyphs ? "pill-picker-glyph-value" : "pill-picker-value"}>
          {named ? named : glyphs || grouped ? (selected: string | null) => { const option = options.find(item => item.value === selected); return <>{option?.icon}<span className="pill-picker-value">{option?.group ? `${option.group} · ${option.label}` : option?.label ?? placeholder}</span></>; } : undefined}
        </Select.Value>
        <Select.Icon className="pill-picker-icon">{compactIcon || <ChevronDown size={14} />}</Select.Icon>
      </Select.Trigger>
      <Select.Portal container={portalContainer}>
        <Select.Positioner alignItemWithTrigger={false} align="start" {...overlayPositioning} className={`pill-picker-positioner${field ? " pill-picker-field-positioner" : ""}`}>
          <Select.Popup className={`overlay-surface pill-picker-popup${field ? " pill-picker-field-popup" : variant === "filter" ? " pill-picker-filter-popup" : ""}`} aria-label={ariaLabel}>
            <Select.List className="pill-picker-list">
              {groups.map(group => group ? <Select.Group key={group}>
                <Select.GroupLabel className="px-3 pt-3 pb-1 text-xs font-medium text-muted-foreground">{group}</Select.GroupLabel>
                {options.filter(option => option.group === group).map(optionRow)}
              </Select.Group> : options.filter(option => !option.group).map(optionRow))}
              {footerAction && <>
                <Select.Separator className="my-1 h-px bg-border" />
                <Select.Item value={FOOTER_ACTION_VALUE} className="overlay-item pill-picker-option">
                  <span className="overlay-item-check" aria-hidden="true" />
                  <Select.ItemText className="overlay-item-label">{footerAction.label}</Select.ItemText>
                  {footerAction.icon && <span className="inline-flex shrink-0 text-muted-foreground" aria-hidden="true">{footerAction.icon}</span>}
                </Select.Item>
              </>}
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
  const describedBy = useId();
  const label = (item: string) => options.find(option=>option.value===item)?.label ?? item;
  const description = (item: string) => options.find(option=>option.value===item)?.description;
  // A search matches an option's name or its description, such as a model's ID.
  const matches = (item: string, query: string) => {
    const words = query.trim().toLowerCase();
    return !words || [label(item), description(item) ?? ""].some(text => text.toLowerCase().includes(words));
  };
  return <Combobox.Root inputValue={search} onInputValueChange={setSearch} onOpenChange={open => { if (!open) setSearch(""); }} items={options.map(option=>option.value)} defaultValue={defaultValue}
    // An empty value is no choice yet, so the trigger shows the placeholder.
    value={value === "" ? null : value}
    itemToStringLabel={label} filter={matches} disabled={disabled} name={name} form={form} id={id} required={required}
    onValueChange={next=>{if(next!==null)onChange?.(next);}}>
    <Combobox.Trigger className={`pill-picker-trigger${field ? " pill-picker-field" : ""}`} aria-label={ariaLabel} title={value ? label(value) : undefined} autoFocus={autoFocus}
      render={<Button type="button" size="sm" variant={field ? "outline" : "secondary"} />}>
      <span className="pill-picker-value"><Combobox.Value placeholder={placeholder}/></span><Combobox.Icon className="pill-picker-icon"><ChevronDown size={14}/></Combobox.Icon>
    </Combobox.Trigger>
    <Combobox.Portal container={portalContainer}>
      <Combobox.Positioner align="start" {...overlayPositioning} className={`pill-picker-positioner${field ? " pill-picker-field-positioner" : ""}`}>
        <Combobox.Popup className="overlay-surface pill-picker-popup" aria-label={ariaLabel}>
          <SearchInput label={`Search ${ariaLabel.toLowerCase()}`} value={search} onChange={setSearch} renderInput={props => <Combobox.Input {...props} />} />
          <Combobox.Empty className="pill-picker-empty">No matching models</Combobox.Empty>
          <Combobox.List className="pill-picker-list">
            {(item: string, index: number)=><Combobox.Item key={item} value={item} disabled={options.find(option=>option.value===item)?.disabled} className="overlay-item pill-picker-option"
              aria-labelledby={description(item) ? `${describedBy}-${index}-label` : undefined} aria-describedby={description(item) ? `${describedBy}-${index}` : undefined}><span className="overlay-item-check"><Combobox.ItemIndicator><Check size={16} aria-hidden="true"/></Combobox.ItemIndicator></span>{description(item)
              ? <span className="pill-picker-option-text"><span id={`${describedBy}-${index}-label`} className="overlay-item-label">{label(item)}</span><span id={`${describedBy}-${index}`} className="pill-picker-option-description">{description(item)}</span></span>
              : <span className="overlay-item-label">{label(item)}</span>}</Combobox.Item>}
          </Combobox.List>
        </Combobox.Popup>
      </Combobox.Positioner>
    </Combobox.Portal>
  </Combobox.Root>;
}
