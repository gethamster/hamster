import "./compact-controls.css";
import { Plus, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { useSettingsLayout } from "./SettingsLayout";

/** Shared position and add/cancel treatment for panel creation forms. */
export function PanelAddAction({
  label,
  ariaLabel,
  open,
  onToggle,
  compact = false,
  disabled = false,
  navigation = false,
}: {
  compact?: boolean;
  disabled?: boolean;
  navigation?: boolean;
  label: string;
  ariaLabel?: string;
  open: boolean;
  onToggle: () => void;
}) {
  const Icon = open ? X : Plus;
  const settings = useSettingsLayout();
  return (
    <div
      className={`panel-add-action flex justify-end${compact ? " panel-add-action-compact" : " compact-controls"}${!compact && !settings ? " mb-4" : ""}`}
    >
      <Button
        type="button"
        disabled={disabled}
        data-new-action={!open || undefined}
        className={!open ? "text-foreground disabled:opacity-100" : undefined}
        size={compact ? "icon-sm" : "sm"}
        variant={compact ? "ghost" : "secondary"}
        aria-label={open ? "Cancel" : ariaLabel ?? label}
        title={compact ? (open ? "Cancel" : label) : undefined}
        aria-expanded={navigation ? undefined : open}
        onClick={onToggle}
      >
        {(!open || compact) && <Icon size={14} aria-hidden="true" />}
        {!compact && (open ? "Cancel" : label)}
      </Button>
    </div>
  );
}
