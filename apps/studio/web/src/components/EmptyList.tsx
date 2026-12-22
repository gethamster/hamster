import type { ReactNode } from "react";
import { Button } from "@/components/ui/button";
import { StatusRegion } from "./StatusRegion";
import { Empty, EmptyDescription } from "./ui/empty";

/** The centred message under a list with nothing to show, with an optional
 * outline action (reset the filters, start the first item). A list that failed
 * to load shows its error here as an alert instead of claiming it is empty. */
export function EmptyList({ message, action, role = "status", className = "" }: {
  message: ReactNode;
  action?: { label: string; onClick: () => void; disabled?: boolean };
  role?: "status" | "alert";
  className?: string;
}) {
  const content = <Empty className={`empty-list ${className}`} role={role === "alert" ? "alert" : undefined}>
    <EmptyDescription className="text-base">{message}</EmptyDescription>
    {action && <Button variant="outline" disabled={action.disabled} onClick={action.onClick}>{action.label}</Button>}
  </Empty>;
  return role === "alert" ? content : <StatusRegion className="flex min-h-0 flex-1">{content}</StatusRegion>;
}
