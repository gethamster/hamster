import type { KeyboardEvent, ReactNode, Ref } from "react";
import { LayoutGrid, List, SlidersHorizontal, type LucideIcon } from "lucide-react";
import { cn } from "cn";
import { Button, touchTarget } from "@/components/ui/button";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { PillPicker } from "./PillPicker";
import { overlayPositioning } from "./overlay";

export type ListDisplayOption = { value: string; label: string; icon?: LucideIcon };
type Option = ListDisplayOption;
/** View choices for a collection shown as rows or as a card grid. */
export const cardViews: Option[] = [{ value: "list", label: "List", icon: List }, { value: "cards", label: "Cards", icon: LayoutGrid }];

/* v1 display-settings chips: outline when idle, secondary when chosen. This stays apart
   from PageTabs, whose muted ghost tabs are a different v1 control; both use Button. On touch screens
   the chips grow and spread so their 44px targets never overlap. A group is a few short choices on one row; a set that
   grows with the project's data is a `picker` section instead. */
function ChipGroup({ label, ariaLabel, value, onChange, options, size, picker }: {
  label?: string; ariaLabel: string; value: string; onChange: (value: string) => void;
  options: Option[]; size: "view" | "option"; picker?: boolean;
}) {
  return <div>
    {label && <div className="mb-2 text-sm font-medium text-foreground">{label}</div>}
    {picker ? <div className="flex w-0 min-w-full"><PillPicker variant="filter" ariaLabel={ariaLabel} value={value} onChange={onChange}
      options={options.map(({ value, label }) => ({ value, label }))} /></div>
    : <div className={cn("list-display-chips flex gap-1", size === "view" && "pointer-coarse:gap-3")} role="group" aria-label={ariaLabel}>
      {options.map(({ value: option, label, icon: Icon }) =>
        <Button key={option} type="button" size={size === "view" ? "sm" : "xs"} variant={option === value ? "secondary" : "outline"} className={cn("gap-1.5", touchTarget, size === "view" ? "h-(--height-control-sm) px-3 pointer-coarse:h-(--height-control)"
            : "pointer-coarse:h-(--height-control) pointer-coarse:min-w-10")}
          aria-pressed={option === value} onClick={() => onChange(option)}>
          {Icon && <Icon aria-hidden="true" />}{label}
        </Button>)}
    </div>}
  </div>;
}

/* Arrow keys move between every chip in the popover; a text box and a picker keep their own arrow keys, and Tab its native order. */
function moveFocus(event: KeyboardEvent<HTMLDivElement>) {
  const step = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[event.key];
  if (!step || !(event.target as Element).closest(".list-display-chips")) return;
  const chips = [...event.currentTarget.querySelectorAll<HTMLButtonElement>(".list-display-chips > button")];
  const index = chips.indexOf(document.activeElement as HTMLButtonElement);
  event.preventDefault();
  chips[(index + step + chips.length) % chips.length]?.focus();
}

/** One more labelled row of choices, such as a sort order or an on/off switch.
 * `picker` offers the choices in a dropdown, for a set whose size depends on the project's data. */
export type ListDisplaySection = { label: string; ariaLabel: string; value: string; onChange: (value: string) => void; options: Option[]; picker?: boolean };

/** Labelled choices behind one toolbar button: a list's display settings, or its filters under their own `title` and `icon`.
 * `children` follow the choices, for a setting that is typed. */
export function ListDisplay({ title = "Display", icon: Icon = SlidersHorizontal, align = "end", triggerRef, children, group, onGroup, groups, view, onView, views = [], viewLabel = "Thread view", label = "", ariaLabel = "Group threads", sections = [] }: {
  title?: string; icon?: LucideIcon; align?: "start" | "end"; triggerRef?: Ref<HTMLButtonElement>; children?: ReactNode;
  view?: string; onView?: (value: string) => void; views?: Option[]; viewLabel?: string;
  label?: string; ariaLabel?: string;
  group?: string; onGroup?: (value: string) => void; groups?: Option[];
  sections?: ListDisplaySection[];
}) {
  // Below the toolbar's 42rem the trigger shows only its icon, as a square control.
  return <Popover>
    <PopoverTrigger ref={triggerRef} aria-label={title} render={<Button variant="outline" size="sm" className={cn("@max-2xl/list-toolbar:w-(--height-control) @max-2xl/list-toolbar:px-0", touchTarget)} />}>
      <Icon size={14} /><span className="@max-2xl/list-toolbar:hidden">{title}</span>
    </PopoverTrigger>
    <PopoverContent aria-label={title} side="bottom" align={align} sideOffset={overlayPositioning.sideOffset}
      className="max-h-(--available-height) w-max max-w-(--available-width) min-w-64 gap-4 overflow-y-auto p-3" onKeyDown={moveFocus}>
      {view && onView && views.length > 0 && <ChipGroup label="View" ariaLabel={viewLabel} value={view} onChange={onView} options={views} size="view" />}
      {groups && onGroup && <ChipGroup label={label || (view ? "Group by" : "")} ariaLabel={ariaLabel} value={group ?? ""} onChange={onGroup} options={groups} size="option" />}
      {sections.map(section => <ChipGroup key={section.ariaLabel} {...section} size="option" />)}
      {children}
    </PopoverContent>
  </Popover>;
}
