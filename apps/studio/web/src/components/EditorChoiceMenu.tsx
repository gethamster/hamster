import { Popover } from "@base-ui/react/popover";
import { useState } from "react";
import { Check, ChevronDown } from "lucide-react";
import { Button } from "@/components/ui/button";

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
    <Popover.Positioner sideOffset={6} align="start" className="editor-choice-positioner">
      <Popover.Popup finalFocus={false} className="editor-choice-menu" aria-label={label}>
        {options.map(option => <Button key={option.value} variant="ghost" size="sm"
          aria-pressed={value === option.value} onMouseDown={event => event.preventDefault()}
          onClick={() => { setOpen(false); onChange(option.value); }}>
          <span>{option.label}</span>{value === option.value && <Check size={13} />}
        </Button>)}
      </Popover.Popup>
    </Popover.Positioner>
    </Popover.Portal>
  </Popover.Root>;
}
