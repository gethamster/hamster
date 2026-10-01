import { Plus, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import "./panel-add-action.css";

/** Shared position and add/cancel treatment for panel creation forms. */
export function PanelAddAction({
  label,
  open,
  onToggle,
}: {
  label: string;
  open: boolean;
  onToggle: () => void;
}) {
  const Icon = open ? X : Plus;
  return (
    <div className="panel-add-action">
      <Button
        type="button"
        size="sm"
        variant="outline"
        aria-expanded={open}
        onClick={onToggle}
      >
        <Icon size={14} aria-hidden="true" />
        {open ? "Cancel" : label}
      </Button>
    </div>
  );
}
