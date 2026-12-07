import { useId, useRef, type ReactNode, type Ref } from "react";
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

/** A field's own error: `describedBy` adds its id to the field's other descriptions, and `alert`
 * is the `role="alert"` line under the field (`className` adds a caller's own hook). */
export function useFieldError(error: string | undefined, className = "") {
  const id = useId();
  return {
    describedBy: (...others: (string | false | null | undefined)[]) => [...others, error && id].filter(Boolean).join(" ") || undefined,
    alert: error ? <p id={id} className={`field-error field-alert ${className}`.trim()} role="alert">{error}</p> : null,
  };
}

/** The field's circular submit; with `stop` it becomes a stop button that opens a confirmation. */
export function FieldSubmit({ label, disabled = false, stop, ref }: {
  label: string;
  disabled?: boolean;
  /** `expanded` when the stop opens a confirmation; without it the stop acts at once. */
  stop?: { expanded?: boolean; onSelect: () => void };
  ref?: Ref<HTMLButtonElement>;
}) {
  // A pointer press does what the button was when the press began. The button can turn between
  // pointer down and up (a send empties the field, a refusal puts its text back): a press that
  // began on Stop never sends, and one that began on Send never opens the stop confirmation.
  // A keyboard press has no pointer down (`detail` 0) and does what the button is.
  const pressedAs = useRef<"stop" | "submit" | null>(null);
  const role = stop ? "stop" : "submit";
  return <Button ref={ref} className="field-submit disabled:bg-hover-solid disabled:text-muted-foreground disabled:opacity-100" size="icon" type={stop ? "button" : "submit"} aria-label={label} title={stop ? label : undefined}
    disabled={disabled} {...(stop?.expanded !== undefined && confirmButtonProps(stop.expanded, stop.onSelect))}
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
