import { Popover } from "@base-ui/react/popover";
import { SlidersHorizontal } from "lucide-react";
import { Button } from "@/components/ui/button";
import { PageTabs } from "./PageTabs";

type Option = { value: string; label: string };
export function ListDisplay({ group, onGroup, groups, view, onView, label = "", ariaLabel = "Group threads" }: {
  view?: string; onView?: (value: string) => void;
  label?: string; ariaLabel?: string;
  group: string; onGroup: (value: string) => void; groups: Option[];
}) {
  return <Popover.Root>
    <Popover.Trigger render={<Button variant="secondary" size="sm" className="list-display-trigger" />}>
      <SlidersHorizontal size={14} />Display
    </Popover.Trigger>
    <Popover.Portal>
      <Popover.Positioner sideOffset={6} align="end" className="list-display-positioner">
        <Popover.Popup className="list-display-popup">
          {view && onView && <><span>View</span><PageTabs ariaLabel="Thread view" value={view} onChange={onView} items={[{value: "list", label: "List"}, {value: "tree", label: "Tree"}]} /></>}
          {(label || view) && <span>{label || "Group by"}</span>}
          <PageTabs ariaLabel={ariaLabel} value={group} onChange={onGroup} items={groups} />
        </Popover.Popup>
      </Popover.Positioner>
    </Popover.Portal>
  </Popover.Root>;
}
