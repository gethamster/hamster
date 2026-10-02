import { Popover } from "@base-ui/react/popover";
import { SlidersHorizontal } from "lucide-react";
import { Button } from "@/components/ui/button";
import { PageTabs } from "./PageTabs";

type Option = { value: string; label: string };
export function ListDisplay({ group, onGroup, groups }: {
  group: string; onGroup: (value: string) => void; groups: Option[];
}) {
  return <Popover.Root>
    <Popover.Trigger render={<Button variant="secondary" size="sm" className="list-display-trigger" />}>
      <SlidersHorizontal size={14} />Display
    </Popover.Trigger>
    <Popover.Portal>
      <Popover.Positioner sideOffset={6} align="end" className="list-display-positioner">
        <Popover.Popup className="list-display-popup">
          <span>Group by</span>
          <PageTabs ariaLabel="Group threads" value={group} onChange={onGroup} items={groups} />
        </Popover.Popup>
      </Popover.Positioner>
    </Popover.Portal>
  </Popover.Root>;
}
