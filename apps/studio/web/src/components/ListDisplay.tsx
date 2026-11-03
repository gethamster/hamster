import type { KeyboardEvent } from "react";
import { Popover } from "@base-ui/react/popover";
import { List, ListTree, SlidersHorizontal, type LucideIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
import "./overlay.css";

type Option = { value: string; label: string; icon?: LucideIcon };
const defaultViewOptions: Option[] = [{ value: "list", label: "List", icon: List }, { value: "tree", label: "Tree", icon: ListTree }];

function ChipGroup({ label, ariaLabel, value, onChange, options, size }: {
  label?: string; ariaLabel: string; value: string; onChange: (value: string) => void;
  options: Option[]; size: "view" | "option";
}) {
  return <div className="list-display-group">
    {label && <div className="list-display-label">{label}</div>}
    <div className={`list-display-chips list-display-chips-${size}`} role="group" aria-label={ariaLabel}>
      {options.map(({ value: option, label, icon: Icon }) =>
        <button key={option} type="button" className="list-display-chip" aria-pressed={option === value}
          onClick={() => onChange(option)}>
          {Icon && <Icon size={14} aria-hidden="true" />}{label}
        </button>)}
    </div>
  </div>;
}

/* Arrow keys move between every chip in the popover; Tab keeps its native order. */
function moveFocus(event: KeyboardEvent<HTMLDivElement>) {
  const step = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[event.key];
  if (!step) return;
  const chips = [...event.currentTarget.querySelectorAll<HTMLButtonElement>(".list-display-chip")];
  const index = chips.indexOf(document.activeElement as HTMLButtonElement);
  event.preventDefault();
  chips[(index + step + chips.length) % chips.length]?.focus();
}

export function ListDisplay({ group, onGroup, groups, view, onView, views = defaultViewOptions, viewLabel = "Thread view", label = "", ariaLabel = "Group threads" }: {
  view?: string; onView?: (value: string) => void; views?: Option[]; viewLabel?: string;
  label?: string; ariaLabel?: string;
  group?: string; onGroup?: (value: string) => void; groups?: Option[];
}) {
  return <Popover.Root>
    <Popover.Trigger aria-label="Display" render={<Button variant="outline" size="sm" className="list-display-trigger" />}>
      <SlidersHorizontal size={14} /><span className="list-display-trigger-label">Display</span>
    </Popover.Trigger>
    <Popover.Portal>
      <Popover.Positioner side="bottom" align="end" sideOffset={4} collisionPadding={16} className="list-display-positioner">
        <Popover.Popup className="list-display-popup" onKeyDown={moveFocus}>
          {view && onView && <ChipGroup label="View" ariaLabel={viewLabel} value={view} onChange={onView} options={views} size="view" />}
          {group !== undefined && onGroup && groups && <ChipGroup label={label || (view ? "Group by" : "")} ariaLabel={ariaLabel} value={group} onChange={onGroup} options={groups} size="option" />}
        </Popover.Popup>
      </Popover.Positioner>
    </Popover.Portal>
  </Popover.Root>;
}
