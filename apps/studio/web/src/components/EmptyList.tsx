import { Button } from "@/components/ui/button";
import { StatusRegion } from "./StatusRegion";

/** The centred message under a list with nothing to show, with an optional
 * outline action (reset the filters, start the first item). A list that failed
 * to load shows its error here as an alert instead of claiming it is empty. */
export function EmptyList({ message, action, role = "status" }: {
  message: string;
  action?: { label: string; onClick: () => void; disabled?: boolean };
  role?: "status" | "alert";
}) {
  const content = <>
    <p>{message}</p>
    {action && <Button variant="outline" disabled={action.disabled} onClick={action.onClick}>{action.label}</Button>}
  </>;
  return role === "alert" ? <div className="empty-list" role="alert">{content}</div> : <StatusRegion className="empty-list">{content}</StatusRegion>;
}
