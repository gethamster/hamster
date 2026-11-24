import type { ReactNode } from "react";
import { ChevronRight } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";

/** More detail behind one small pill ("Details", "2 results"); opening it shows the content under the pill. */
export function EvidenceDisclosure({ label = "Evidence", children, onOpenChange }: {
  label?: string; children: ReactNode; onOpenChange?: (open: boolean) => void;
}) {
  return <Collapsible className="evidence-disclosure min-w-0 text-sm text-secondary-foreground" onOpenChange={onOpenChange}>
    <CollapsibleTrigger render={<Button variant="secondary" size="xs" className="group/disclosure max-w-full" title={label} />}>
      <ChevronRight aria-hidden="true" className="transition-transform group-data-[panel-open]/disclosure:rotate-90" />
      <span className="min-w-0 truncate">{label}</span>
    </CollapsibleTrigger>
    <CollapsibleContent className="grid gap-2 px-1 pt-2 wrap-anywhere [&_p]:m-0 [&_dl]:m-0 [&_dl]:grid [&_dl]:grid-cols-[max-content_minmax(0,1fr)] [&_dl]:gap-x-3 [&_dl]:gap-y-0.5 [&_dt]:text-muted-foreground [&_dd]:m-0">{children}</CollapsibleContent>
  </Collapsible>;
}
