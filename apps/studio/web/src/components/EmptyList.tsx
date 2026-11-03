import { Button } from "@/components/ui/button";

/** The centred message under a list with nothing to show, with an optional
 * outline action (reset the filters, start the first item). */
export function EmptyList({ message, action }: {
  message: string;
  action?: { label: string; onClick: () => void; disabled?: boolean };
}) {
  return <div className="empty-list" role="status">
    <p>{message}</p>
    {action && <Button variant="outline" disabled={action.disabled} onClick={action.onClick}>{action.label}</Button>}
  </div>;
}
