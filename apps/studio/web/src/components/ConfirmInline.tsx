import type { KeyboardEvent, ReactNode } from "react";
import { Button } from "@/components/ui/button";

/**
 * In-place confirmation for an action that destroys data or breaks a live integration.
 * Cancel takes focus, so a stray Enter never confirms; Escape cancels. In a DetailRow `panel`,
 * the destructive tone outlines the card (detail-row.css).
 */
export function ConfirmInline({ label, message, confirmLabel, busy = false, autoFocus = true, onConfirm, onCancel }: {
  /** Names the region, such as "Delete DEPLOY_KEY". */
  label: string;
  /** Names the object and the consequence: "Delete DEPLOY_KEY? You cannot undo this." */
  message: ReactNode;
  confirmLabel: string;
  busy?: boolean;
  autoFocus?: boolean;
  onConfirm: () => void;
  onCancel: () => void;
}) {
  const onKeyDown = (event: KeyboardEvent) => {
    if (event.key !== "Escape" || busy) return;
    event.preventDefault();
    event.stopPropagation();
    onCancel();
  };
  return <section aria-label={label} data-tone="destructive" className="grid gap-3 text-sm" onKeyDown={onKeyDown}>
    <p>{message}</p>
    <div className="flex flex-wrap gap-2">
      <Button type="button" size="sm" variant="destructive" disabled={busy} onClick={onConfirm}>{confirmLabel}</Button>
      <Button type="button" size="sm" variant="ghost" autoFocus={autoFocus} disabled={busy} onClick={onCancel}>Cancel</Button>
    </div>
  </section>;
}
