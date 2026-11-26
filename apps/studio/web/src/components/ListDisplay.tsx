import type { KeyboardEvent } from "react";
import { LayoutGrid, List, SlidersHorizontal, type LucideIcon } from "lucide-react";
import { cn } from "cn";
import { Button } from "@/components/ui/button";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { overlayPositioning } from "./overlay";

export type ListDisplayOption = { value: string; label: string; icon?: LucideIcon };
type Option = ListDisplayOption;
/** View choices for a collection shown as rows or as a card grid. */
export const cardViews: Option[] = [{ value: "list", label: "List", icon: List }, { value: "cards", label: "Cards", icon: LayoutGrid }];

/* v1 display-settings chips: outline when idle, secondary when chosen. This stays apart
   from PageTabs, whose muted ghost tabs are a different v1 control; both use Button. */
function ChipGroup({ label, ariaLabel, value, onChange, options, size }: {
  label?: string; ariaLabel: string; value: string; onChange: (value: string) => void;
  options: Option[]; size: "view" | "option";
}) {
  return <div>
    {label && <div className="mb-2 text-sm font-medium text-foreground">{label}</div>}
    <div className={cn("list-display-chips flex gap-1", size === "view" ? "flex-nowrap" : "w-0 min-w-full flex-wrap")} role="group" aria-label={ariaLabel}>
      {options.map(({ value: option, label, icon: Icon }) =>
        <Button key={option} type="button" size={size === "view" ? "sm" : "xs"} variant={option === value ? "secondary" : "outline"} className={cn("gap-1.5", size === "view" && "h-(--height-control-sm) px-3")}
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

/** One more labelled row of choices, such as a sort order or an on/off switch. */
export type ListDisplaySection = { label: string; ariaLabel: string; value: string; onChange: (value: string) => void; options: Option[] };

export function ListDisplay({ group, onGroup, groups, view, onView, views = [], viewLabel = "Thread view", label = "", ariaLabel = "Group threads", sections = [] }: {
  view?: string; onView?: (value: string) => void; views?: Option[]; viewLabel?: string;
  label?: string; ariaLabel?: string;
  group?: string; onGroup?: (value: string) => void; groups?: Option[];
  sections?: ListDisplaySection[];
}) {
  // Below the toolbar's 42rem the trigger shows only its icon, as a square control.
  return <Popover>
    <PopoverTrigger aria-label="Display" render={<Button variant="outline" size="sm" className="@max-2xl/list-toolbar:w-(--height-control) @max-2xl/list-toolbar:px-0" />}>
      <SlidersHorizontal size={14} /><span className="@max-2xl/list-toolbar:hidden">Display</span>
    </PopoverTrigger>
    <PopoverContent side="bottom" align="end" sideOffset={overlayPositioning.sideOffset}
      className="w-max min-w-64 gap-4 p-3" onKeyDown={moveFocus}>
      {view && onView && views.length > 0 && <ChipGroup label="View" ariaLabel={viewLabel} value={view} onChange={onView} options={views} size="view" />}
      {groups && onGroup && <ChipGroup label={label || (view ? "Group by" : "")} ariaLabel={ariaLabel} value={group ?? ""} onChange={onGroup} options={groups} size="option" />}
      {sections.map(section => <ChipGroup key={section.ariaLabel} {...section} size="option" />)}
    </PopoverContent>
  </Popover>;
}
