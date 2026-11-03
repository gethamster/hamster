import { Button } from "@/components/ui/button";

/** The centred message under a list with nothing to show, with an optional
 * outline action (reset the filters, start the first item). A list that failed
 * to load shows its error here as an alert instead of claiming it is empty. */
export function EmptyList({ message, action, role = "status" }: {
  message: string;
  action?: { label: string; onClick: () => void; disabled?: boolean };
  role?: "status" | "alert";
}) {
  return <div className="empty-list" role={role}>
    <p>{message}</p>
    {action && <Button variant="outline" disabled={action.disabled} onClick={action.onClick}>{action.label}</Button>}
  </div>;
}
