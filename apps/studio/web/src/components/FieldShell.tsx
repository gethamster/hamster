import { useRef, type ReactNode, type Ref } from "react";
import { ArrowUp, Square } from "lucide-react";
import { Button } from "@/components/ui/button";
import { confirmButtonProps } from "./ConfirmPopover";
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
  // A pointer press does what the button was when the press began. The button can turn between
  // pointer down and up (a send empties the field, a refusal puts its text back): a press that
  // began on Stop never sends, and one that began on Send never opens the stop confirmation.
  // A keyboard press has no pointer down (`detail` 0) and does what the button is.
  const pressedAs = useRef<"stop" | "submit" | null>(null);
  const role = stop ? "stop" : "submit";
  return <Button ref={ref} className="field-submit" size="icon" type={stop ? "button" : "submit"} aria-label={label} title={stop ? label : undefined}
    disabled={disabled} {...(stop && confirmButtonProps(stop.expanded, stop.onSelect))}
    onPointerDown={() => { pressedAs.current = role; }}
    onClick={event => {
      const began = pressedAs.current;
      pressedAs.current = null;
      if (event.detail > 0 && began && began !== role) event.preventDefault();
      else stop?.onSelect();
    }}>
    {stop ? <Square className="field-stop-icon" size={14} fill="currentColor" aria-hidden="true" /> : <ArrowUp size={18} aria-hidden="true" />}
  </Button>;
}
