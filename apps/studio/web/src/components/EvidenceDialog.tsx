import { useRef, type ReactNode } from "react";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogHeader, DialogTitle, DialogTrigger } from "@/components/ui/dialog";

/** Optional evidence opens over its Settings screen, with one scrolling body for details and logs. */
export function EvidenceDialog({ label = "Evidence", triggerLabel, children, onOpenChange }: {
  label?: string;
  triggerLabel?: string;
  children: ReactNode;
  onOpenChange?: (open: boolean) => void;
}) {
  const body = useRef<HTMLDivElement>(null);
  return <Dialog onOpenChange={open => onOpenChange?.(open)}>
    <DialogTrigger render={<Button variant="secondary" size="sm" className="justify-self-start" />}>
      {triggerLabel ?? label}
    </DialogTrigger>
    <DialogContent aria-describedby={undefined} initialFocus={body}
      className="max-h-5/6 grid-rows-[auto_minmax(0,1fr)] overflow-hidden sm:max-w-4xl">
      <DialogHeader className="pr-8">
        <DialogTitle className="wrap-anywhere">{label}</DialogTitle>
      </DialogHeader>
      <div ref={body} tabIndex={0} role="region" aria-label={`${label} content`}
        className="grid min-h-0 min-w-0 gap-3 overflow-y-auto overscroll-contain rounded-sm wrap-anywhere outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/50 [&>*]:min-w-0 [&_p]:m-0 [&_dl]:m-0 [&_dl]:grid [&_dl]:grid-cols-[minmax(0,1fr)_minmax(0,2fr)] [&_dl]:gap-x-3 [&_dl]:gap-y-1 [&_dt]:min-w-0 [&_dt]:text-muted-foreground [&_dd]:m-0 [&_dd]:min-w-0 [&_pre]:m-0 [&_pre]:max-h-none [&_pre]:overflow-visible [&_pre]:whitespace-pre-wrap">
        {children}
      </div>
    </DialogContent>
  </Dialog>;
}
