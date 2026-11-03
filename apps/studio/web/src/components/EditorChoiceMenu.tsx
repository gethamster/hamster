import { Popover } from "@base-ui/react/popover";
import { useState } from "react";
import { Check, ChevronDown } from "lucide-react";
import { Button } from "@/components/ui/button";
import { overlayPositioning } from "./overlay";
import "./overlay.css";

export function EditorChoiceMenu({ container, label, value, placeholder, options, onChange }: {
  container: HTMLElement;
  label: string; value: string; placeholder?: string;
  options: { value: string; label: string }[]; onChange: (value: string) => void;
}) {
  const [open, setOpen] = useState(false);
  return <Popover.Root open={open} onOpenChange={setOpen}>
    <Popover.Trigger render={<Button variant="ghost" size="sm" />} aria-label={label}
      onMouseDown={event => event.preventDefault()}>
      {options.find(option => option.value === value)?.label || placeholder}<ChevronDown size={12} />
    </Popover.Trigger>
    <Popover.Portal container={container}>
    <Popover.Positioner {...overlayPositioning} align="start" className="editor-choice-positioner">
      <Popover.Popup finalFocus={false} className="overlay-surface editor-choice-menu" aria-label={label}>
        {options.map(option => <button key={option.value} type="button" className="overlay-item editor-choice-option"
          aria-pressed={value === option.value} onMouseDown={event => event.preventDefault()}
          onClick={() => { setOpen(false); onChange(option.value); }}>
          <span className="overlay-item-check">{value === option.value && <Check size={16} aria-hidden="true" />}</span>
          <span className="overlay-item-label">{option.label}</span>
        </button>)}
      </Popover.Popup>
    </Popover.Positioner>
    </Popover.Portal>
  </Popover.Root>;
}
