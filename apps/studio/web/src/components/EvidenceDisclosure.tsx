import type { ReactNode } from "react";
import { ChevronRight } from "lucide-react";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";

/** A plain accordion row for optional detail, with the content directly beneath it. */
export function EvidenceDisclosure({ label = "Evidence", children, onOpenChange }: {
  label?: string; children: ReactNode; onOpenChange?: (open: boolean) => void;
}) {
  return <Collapsible className="evidence-disclosure min-w-0 text-sm text-secondary-foreground" onOpenChange={onOpenChange}>
    <CollapsibleTrigger className="group/disclosure flex min-h-(--height-control) w-full min-w-0 items-center justify-between gap-3 rounded-md px-1 text-left font-medium outline-none hover:text-foreground focus-visible:bg-hover focus-visible:text-foreground">
      <span className="min-w-0 wrap-anywhere">{label}</span>
      <ChevronRight aria-hidden="true" className="size-4 shrink-0 transition-transform group-data-[panel-open]/disclosure:rotate-90 motion-reduce:transition-none" />
    </CollapsibleTrigger>
    <CollapsibleContent className="grid gap-2 px-1 pt-2 wrap-anywhere [&_p]:m-0 [&_dl]:m-0 [&_dl]:grid [&_dl]:grid-cols-[max-content_minmax(0,1fr)] [&_dl]:gap-x-3 [&_dl]:gap-y-0.5 [&_dt]:text-muted-foreground [&_dd]:m-0">{children}</CollapsibleContent>
  </Collapsible>;
}
