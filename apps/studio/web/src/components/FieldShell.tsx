import type { ReactNode, Ref } from "react";
import { ArrowUp, Square } from "lucide-react";
import { Button } from "@/components/ui/button";
import "./field-shell.css";

export function FieldShell({ children, compact = false, className = "" }: {
  children: ReactNode;
  compact?: boolean;
  className?: string;
}) {
  return <div className={`field-shell${compact ? " field-shell-compact" : ""} ${className}`}>{children}</div>;
}

/** The field's circular submit; with `stop` it becomes a stop button that opens a confirmation. */
export function FieldSubmit({ label, disabled = false, stop, ref }: {
  label: string;
  disabled?: boolean;
  stop?: { expanded: boolean; onSelect: () => void };
  ref?: Ref<HTMLButtonElement>;
}) {
  return <Button ref={ref} className="field-submit" size="icon" type={stop ? "button" : "submit"} aria-label={label} title={stop ? label : undefined}
    aria-haspopup={stop ? "dialog" : undefined} aria-expanded={stop?.expanded} disabled={disabled} onClick={stop?.onSelect}
    // Pressing stop again keeps focus in its open confirmation instead of moving it out (which would close it).
    onMouseDown={stop?.expanded ? event => event.preventDefault() : undefined}>
    {stop ? <Square className="field-stop-icon" size={14} fill="currentColor" aria-hidden="true" /> : <ArrowUp size={18} aria-hidden="true" />}
  </Button>;
}
