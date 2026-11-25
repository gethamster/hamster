import { useEffect, useState, type ReactNode } from "react";
import { Button } from "./ui/button";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "./ui/collapsible";
import { StatusRegion } from "./StatusRegion";

/** Review once from the fixed footer, with an optional reason beside the actions. */
export function DocumentReviewActions({ status, canDecide = true, disabled, pending, accepted = false, reason, error, onDecide, actions, label }: {
  disabled: boolean; pending: boolean; reason: ReactNode; error: string;
  status: ReactNode;
  canDecide?: boolean;
  /** An accepted version can be rejected; proposed versions keep both decisions. */
  accepted?: boolean;
  onDecide: (action: "accept" | "reject") => void;
  /** Other reviews keep the same fixed footer while retaining their own action semantics. */
  actions?: ReactNode;
  label?: string;
}) {
  const [reasonOpen, setReasonOpen] = useState(false);
  useEffect(() => { if (error) setReasonOpen(true); }, [error]);
  return <footer className="mt-3 shrink-0 border-t pt-3" role="region" aria-label={label ?? (canDecide ? "Document review" : "Document status")}>
    <Collapsible open={reasonOpen} onOpenChange={setReasonOpen}>
      {canDecide && <CollapsibleContent className="pb-3">{reason}</CollapsibleContent>}
      <div className="flex min-h-8 flex-wrap items-center justify-end gap-2">
        {canDecide && <CollapsibleTrigger render={<Button variant="ghost" size="sm" disabled={pending} className="mr-auto" />}>{reasonOpen ? "Hide reason" : "Add reason"}</CollapsibleTrigger>}
        <div className="ml-auto flex flex-wrap items-center justify-end gap-2">
          <StatusRegion inline>{status}</StatusRegion>
          {actions ?? (canDecide && (accepted ? ["reject"] as const : ["reject", "accept"] as const).map(action => {
            const label = action === "accept" ? "Accept" : "Reject";
            return <Button key={action} variant={action === "accept" ? "default" : "outline"} disabled={disabled} onClick={() => onDecide(action)}>{label}</Button>;
          }))}
        </div>
      </div>
    </Collapsible>
  </footer>;
}
