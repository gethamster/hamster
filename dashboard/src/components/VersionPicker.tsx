import { Popover } from "@base-ui/react/popover";
import { ChevronDown, Check } from "lucide-react";
import { Button } from "@/components/ui/button";

export function VersionPicker({ versions, value, onChange }: {
  versions: { value: string; label: string }[];
  value: string; onChange: (value: string) => void;
}) {
  return <Popover.Root>
    <Popover.Trigger render={<Button variant="secondary" size="sm" aria-label="Choose version" />}>
      {versions.find(version => version.value === value)?.label || value}<ChevronDown size={14} />
    </Popover.Trigger>
    <Popover.Portal><Popover.Positioner sideOffset={6} align="end" className="list-display-positioner">
      <Popover.Popup className="list-display-popup">
        {versions.map(version => <Popover.Close key={version.value} render={<Button variant="ghost" size="sm" onClick={() => onChange(version.value)} />}>
          {version.label}{version.value === value && <Check size={14} />}
        </Popover.Close>)}
      </Popover.Popup>
    </Popover.Positioner></Popover.Portal>
  </Popover.Root>;
}
