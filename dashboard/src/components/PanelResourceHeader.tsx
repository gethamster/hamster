import type { ReactNode } from "react";
import { Menu } from "@base-ui/react/menu";
import { Check, ChevronDown } from "lucide-react";
import { Button } from "@/components/ui/button";
import "./panel-resource-header.css";

export function PanelResourceHeader({
  label,
  items,
  value,
  onChange,
  actions,
  leading,
}: {
  label: string;
  items: { id: string; title: string }[];
  value: string;
  onChange: (id: string) => void;
  actions?: ReactNode;
  leading?: ReactNode;
}) {
  const selected = items.find((item) => item.id === value);
  return (
    <header className="panel-resource-header">
      {leading}
      <Menu.Root>
        <Menu.Trigger
          render={<Button variant="ghost" className="panel-resource-title" />}
          aria-label={`${label}: ${selected?.title || label}`}
        >
          <span>{selected?.title || label}</span>
          <ChevronDown size={14} aria-hidden="true" />
        </Menu.Trigger>
        <Menu.Portal>
          <Menu.Positioner
            side="bottom"
            align="start"
            sideOffset={6}
            className="panel-resource-positioner"
          >
            <Menu.Popup className="panel-resource-menu" aria-label={label}>
              {items.map((item) => (
                <Menu.Item
                  key={item.id}
                  className="panel-resource-option"
                  onClick={() => onChange(item.id)}
                >
                  <span>{item.title}</span>
                  {item.id === value && (
                    <Check size={14} aria-label="Selected" />
                  )}
                </Menu.Item>
              ))}
            </Menu.Popup>
          </Menu.Positioner>
        </Menu.Portal>
      </Menu.Root>
      <div className="panel-resource-actions">{actions}</div>
    </header>
  );
}
