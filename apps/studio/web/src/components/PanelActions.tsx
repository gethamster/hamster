import type { LucideIcon } from "lucide-react";
import { cn } from "cn";
import { Button } from "@/components/ui/button";

/** A row of icon toggles that open a pane's pages. `muted` keeps them faint until pointed at, focused or pressed. */
export function PanelActions({ items, ariaLabel = "Open thread panels", size = "icon-sm", muted = false }: {
  ariaLabel?: string;
  size?: "icon" | "icon-sm";
  muted?: boolean;
  items: { label: string; icon: LucideIcon; active?: boolean; disabled?: boolean; onClick: () => void }[];
}) {
  return <div role="group" aria-label={ariaLabel} className="panel-actions flex items-center gap-0.5">
    {items.map(({ label, icon: Icon, active, disabled, onClick }) => (
      <Button key={label} type="button" size={size} variant={active ? "secondary" : "ghost"}
        className={cn(muted && "text-muted-foreground opacity-45 transition-opacity hover:text-foreground hover:opacity-100 focus-visible:text-foreground focus-visible:opacity-100 aria-pressed:text-foreground aria-pressed:opacity-100 pointer-coarse:opacity-100 motion-reduce:transition-none")}
        title={label} aria-label={label} aria-pressed={active} disabled={disabled} onClick={onClick}>
        <Icon aria-hidden="true" />
      </Button>
    ))}
  </div>;
}
