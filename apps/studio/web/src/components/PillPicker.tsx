import type { RefObject } from "react";
import { Select } from "@base-ui/react/select";
import { Check, ChevronDown } from "lucide-react";
import { Button } from "@/components/ui/button";
import "./overlay.css";
import "./pill-picker.css";

export type PillPickerProps = {
  value?: string;
  defaultValue?: string;
  onChange?: (value: string) => void;
  options: { value: string; label: string }[];
  ariaLabel: string;
  disabled?: boolean;
  autoFocus?: boolean;
  name?: string;
  form?: string;
  id?: string;
  required?: boolean;
  placeholder?: string;
  variant?: "compact" | "field";
  portalContainer?: HTMLElement | RefObject<HTMLElement | null> | null;
};

export function PillPicker({ value, defaultValue, onChange, options, ariaLabel, disabled = false, autoFocus, portalContainer,
  name, form, id, required, placeholder, variant = "compact" }: PillPickerProps) {
  const field = variant === "field";
  return (
    <Select.Root value={value} defaultValue={defaultValue} items={options} disabled={disabled}
      name={name} form={form} id={id} required={required}
      onValueChange={(next) => { if (next !== null) onChange?.(next); }}>
      <Select.Trigger className={`pill-picker-trigger${field ? " pill-picker-field" : ""}`} aria-label={ariaLabel} autoFocus={autoFocus}
        render={<Button size="sm" variant={field ? "outline" : "secondary"} />}>
        <Select.Value placeholder={placeholder} />
        <Select.Icon><ChevronDown size={14} /></Select.Icon>
      </Select.Trigger>
      <Select.Portal container={portalContainer}>
        <Select.Positioner alignItemWithTrigger={false} align="start" sideOffset={4} collisionPadding={16} className={`pill-picker-positioner${field ? " pill-picker-field-positioner" : ""}`}>
          <Select.Popup className={`pill-picker-popup${field ? " pill-picker-field-popup" : ""}`} aria-label={ariaLabel}>
            <Select.List className="pill-picker-list">
              {options.map((option) => (
                <Select.Item key={option.value} value={option.value} className="overlay-item pill-picker-option">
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
