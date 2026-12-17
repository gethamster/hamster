import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { Button } from "./ui/button";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "./ui/collapsible";
import { StatusRegion } from "./StatusRegion";
import { liftToastsAbove } from "./toast-lift";

/** Review once from the fixed footer, with an optional reason beside the actions. */
export function DocumentReviewActions({ status, separateStatus = false, canDecide = true, disabled, pending, accepted = false, reason, error, onDecide, actions, extra, label }: {
  disabled: boolean; pending: boolean; reason: ReactNode; error: string;
  status: ReactNode;
  separateStatus?: boolean;
  canDecide?: boolean;
  /** An accepted version can be archived, after a confirm in the reason area; proposed versions keep both decisions. */
  accepted?: boolean;
  onDecide: (action: "accept" | "reject") => void;
  /** Other reviews keep the same fixed footer while retaining their own action semantics. */
  actions?: ReactNode;
  extra?: ReactNode;
  label?: string;
}) {
  const [reasonOpen, setReasonOpen] = useState(false);
  const [archiving, setArchiving] = useState(false);
  useEffect(() => { if (error) setReasonOpen(true); }, [error]);
  // A toast about a decision must not cover the buttons that make it: at phone width it would sit on
  // them, and while the pointer rests on it sonner keeps it open, so the next click lands on the toast.
  const footer = useRef<HTMLElement>(null);
  useLayoutEffect(() => liftToastsAbove(footer.current!), []);
  const archive = () => { setArchiving(true); setReasonOpen(true); };
  const cancel = () => { setArchiving(false); setReasonOpen(false); };
  const decisions = accepted
    ? archiving
      ? <><Button variant="outline" disabled={pending} onClick={cancel}>Cancel</Button><Button disabled={disabled} onClick={() => onDecide("reject")}>Archive</Button></>
      : <Button variant="outline" disabled={disabled} onClick={archive}>Archive</Button>
    : (["reject", "accept"] as const).map(action => <Button key={action} variant={action === "accept" ? "default" : "outline"} disabled={disabled} onClick={() => onDecide(action)}>{action === "accept" ? "Accept" : "Reject"}</Button>);
  return <footer ref={footer} className="mt-3 shrink-0 border-t pt-3" role="region" aria-label={label ?? (canDecide ? "Document review" : "Document status")}>
    <Collapsible open={reasonOpen} onOpenChange={setReasonOpen}>
      {canDecide && <CollapsibleContent className="pb-3">
        {archiving && <p className="mb-3 text-sm text-muted-foreground">It leaves the list and search. Its history is kept.</p>}
        {reason}
      </CollapsibleContent>}
      <div className="flex min-h-8 flex-wrap items-center justify-end gap-2">
        {canDecide && !archiving && <CollapsibleTrigger render={<Button variant="ghost" size="sm" disabled={pending} className="mr-auto" />}>{reasonOpen ? "Hide reason" : "Add reason"}</CollapsibleTrigger>}
        {separateStatus && <StatusRegion inline>{status}</StatusRegion>}
        <div className="ml-auto flex flex-wrap items-center justify-end gap-2">
          {!separateStatus && <StatusRegion inline>{status}</StatusRegion>}
          {actions ?? (canDecide && decisions)}
        </div>
      </div>
      {extra && <div className="mt-2">{extra}</div>}
    </Collapsible>
  </footer>;
}
