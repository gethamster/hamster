import type { RefObject } from "react";
import { Select } from "@base-ui/react/select";
import { Check, ChevronDown } from "lucide-react";
import { Button } from "@/components/ui/button";
import { overlayPositioning } from "./overlay";
import "./overlay.css";
import "./pill-picker.css";

export function PillPicker({ value, onChange, options, ariaLabel, disabled = false, autoFocus, portalContainer }: {
  value: string;
  onChange: (value: string) => void;
  options: { value: string; label: string }[];
  ariaLabel: string;
  disabled?: boolean;
  autoFocus?: boolean;
  portalContainer?: HTMLElement | RefObject<HTMLElement | null> | null;
}) {
  return (
    <Select.Root value={value} items={options} disabled={disabled}
      onValueChange={(next) => { if (next !== null) onChange(next); }}>
      <Select.Trigger className="pill-picker-trigger" aria-label={ariaLabel} autoFocus={autoFocus} title={options.find((option) => option.value === value)?.label}
        render={<Button size="sm" variant="secondary" />}>
        <Select.Value className="pill-picker-value" />
        <Select.Icon className="pill-picker-icon"><ChevronDown size={14} /></Select.Icon>
      </Select.Trigger>
      <Select.Portal container={portalContainer}>
        <Select.Positioner alignItemWithTrigger={false} align="start" {...overlayPositioning} className="pill-picker-positioner">
          <Select.Popup className="overlay-surface pill-picker-popup" aria-label={ariaLabel}>
            <Select.List className="pill-picker-list">
              {options.map((option) => (
                <Select.Item key={option.value} value={option.value} className="overlay-item pill-picker-option">
                  <span className="overlay-item-check"><Select.ItemIndicator><Check size={16} aria-hidden="true" /></Select.ItemIndicator></span>
                  <Select.ItemText className="overlay-item-label">{option.label}</Select.ItemText>
                </Select.Item>
              ))}
            </Select.List>
          </Select.Popup>
        </Select.Positioner>
      </Select.Portal>
    </Select.Root>
  );
}
