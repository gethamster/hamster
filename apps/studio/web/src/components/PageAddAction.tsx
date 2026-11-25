import { Plus } from "lucide-react";
import { Button } from "./ui/button";

/** A page's add action has one icon, hit target and contrast in every state. */
export function PageAddAction({ label, disabled, onClick }: { label: string; disabled?: boolean; onClick: () => void }) {
  return <Button variant="ghost" size="icon" data-new-action aria-label={label} title={label} disabled={disabled}
    className="text-foreground disabled:opacity-100" onClick={onClick}><Plus aria-hidden="true" /></Button>;
}
