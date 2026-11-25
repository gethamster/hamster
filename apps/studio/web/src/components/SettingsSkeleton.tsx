import { cn } from "cn";
import { Skeleton } from "@/components/ui/skeleton";
import { StatusRegion } from "./StatusRegion";

/** A Settings group while it first loads: the group's label and a card of rows with the same heights as the loaded rows, so
 * nothing moves when the data arrives. `rows` are the card's rows; `controls` adds a control at each row's end. */
export function SettingsSkeleton({ label, rows = 1, controls = true, className }: { label: string; rows?: number; controls?: boolean; className?: string }) {
  return <div data-slot="settings-skeleton" className={cn("grid min-w-0 gap-2", className)}>
    <StatusRegion className="sr-only">{label}</StatusRegion>
    <div className="flex min-h-(--height-control) items-center px-(--card-inset) max-sm:px-1"><Skeleton className="h-4 w-24" /></div>
    <div aria-hidden="true" className="card-surface grid divide-y overflow-hidden rounded-panel border bg-surface-subtle">
      {Array.from({ length: rows }, (_, index) => <div key={index} className="flex min-h-(--card-row-min) items-center gap-3 px-(--card-inset) py-3">
        <Skeleton className="size-5 shrink-0" />
        <div className="grid min-w-0 flex-1 gap-1.5"><Skeleton className="h-4 w-1/3" /><Skeleton className="h-3 w-2/3" /></div>
        {controls && <Skeleton className="h-(--height-control) w-20 shrink-0 rounded-full" />}
      </div>)}
    </div>
  </div>;
}
