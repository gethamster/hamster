import type { LucideIcon } from "lucide-react";
import { Button } from "@/components/ui/button";

export function PanelActions({ items, ariaLabel = "Open thread panels", size = "icon-sm" }: {
  ariaLabel?: string;
  size?: "icon" | "icon-sm";
  items: { label: string; icon: LucideIcon; active?: boolean; disabled?: boolean; onClick: () => void }[];
}) {
  return <div role="group" aria-label={ariaLabel} className="flex items-center gap-0.5">
    {items.map(({ label, icon: Icon, active, disabled, onClick }) => (
      <Button key={label} type="button" size={size} variant={active ? "secondary" : "ghost"}
        title={label} aria-label={label} aria-pressed={active} disabled={disabled} onClick={onClick}>
        <Icon size={17} aria-hidden="true" />
      </Button>
    ))}
  </div>;
}
