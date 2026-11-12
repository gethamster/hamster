import type { ReactNode } from "react";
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

export function FieldSubmit({ label, disabled = false, onStop }: { label: string; disabled?: boolean; onStop?: () => void }) {
  return <Button className={`field-submit${onStop ? " field-submit-stop" : ""}`} size="icon" type={onStop ? "button" : "submit"} aria-label={label} title={onStop ? label : undefined} disabled={disabled} onClick={onStop}>
    {onStop ? <Square className="field-stop-icon" size={14} fill="currentColor" aria-hidden="true" /> : <ArrowUp size={18} aria-hidden="true" />}
  </Button>;
}
