import type { KeyboardEvent } from "react";
import { Popover } from "@base-ui/react/popover";
import { LayoutGrid, List, ListTree, SlidersHorizontal, type LucideIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
import { overlayPositioning } from "./overlay";
import "./overlay.css";

export type ListDisplayOption = { value: string; label: string; icon?: LucideIcon };
type Option = ListDisplayOption;
const threadViews: Option[] = [{ value: "list", label: "List", icon: List }, { value: "tree", label: "Tree", icon: ListTree }];
/** View choices for a collection shown as rows or as a card grid. */
export const cardViews: Option[] = [{ value: "list", label: "List", icon: List }, { value: "cards", label: "Cards", icon: LayoutGrid }];

/* v1 display-settings chips: outline when idle, secondary when chosen. This stays apart
   from PageTabs, whose muted ghost tabs are a different v1 control; both use Button. */
function ChipGroup({ label, ariaLabel, value, onChange, options, size }: {
  label?: string; ariaLabel: string; value: string; onChange: (value: string) => void;
  options: Option[]; size: "view" | "option";
}) {
  return <div className="list-display-group">
    {label && <div className="list-display-label">{label}</div>}
    <div className={`list-display-chips list-display-chips-${size}`} role="group" aria-label={ariaLabel}>
      {options.map(({ value: option, label, icon: Icon }) =>
        <Button key={option} type="button" size={size === "view" ? "sm" : "xs"} variant={option === value ? "secondary" : "outline"}
          aria-pressed={option === value} onClick={() => onChange(option)}>
          {Icon && <Icon aria-hidden="true" />}{label}
        </Button>)}
    </div>
  </div>;
}

/* Arrow keys move between every chip in the popover; Tab keeps its native order. */
function moveFocus(event: KeyboardEvent<HTMLDivElement>) {
  const step = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[event.key];
  if (!step) return;
  const chips = [...event.currentTarget.querySelectorAll<HTMLButtonElement>(".list-display-chips > button")];
  const index = chips.indexOf(document.activeElement as HTMLButtonElement);
  event.preventDefault();
  chips[(index + step + chips.length) % chips.length]?.focus();
}

export function ListDisplay({ group, onGroup, groups, view, onView, views = threadViews, viewLabel = "Thread view", label = "", ariaLabel = "Group threads" }: {
  view?: string; onView?: (value: string) => void; views?: Option[]; viewLabel?: string;
  label?: string; ariaLabel?: string;
  group?: string; onGroup?: (value: string) => void; groups?: Option[];
}) {
  return <Popover.Root>
    <Popover.Trigger aria-label="Display" render={<Button variant="outline" size="sm" className="list-display-trigger" />}>
      <SlidersHorizontal size={14} /><span className="list-display-trigger-label">Display</span>
    </Popover.Trigger>
    <Popover.Portal>
      <Popover.Positioner side="bottom" align="end" {...overlayPositioning} className="list-display-positioner">
        <Popover.Popup className="overlay-surface list-display-popup" onKeyDown={moveFocus}>
          {view && onView && <ChipGroup label="View" ariaLabel={viewLabel} value={view} onChange={onView} options={views} size="view" />}
          {groups && onGroup && <ChipGroup label={label || (view ? "Group by" : "")} ariaLabel={ariaLabel} value={group ?? ""} onChange={onGroup} options={groups} size="option" />}
        </Popover.Popup>
      </Popover.Positioner>
    </Popover.Portal>
  </Popover.Root>;
}
