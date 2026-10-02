import type { InputHTMLAttributes } from "react";
import { FieldShell, FieldSubmit } from "./FieldShell";

export function SubmitField({ value, onChange, onSubmit, label, submitLabel, disabled = false, ...inputProps }: {
  value: string;
  onChange: (value: string) => void;
  onSubmit: () => void;
  label: string;
  submitLabel: string;
  disabled?: boolean;
} & Omit<InputHTMLAttributes<HTMLInputElement>, "value" | "onChange" | "onSubmit" | "aria-label">) {
  return <form className="field-form" onSubmit={(event) => {
    event.preventDefault();
    if (!disabled && value.trim()) onSubmit();
  }}>
    <FieldShell>
      <input {...inputProps} value={value} disabled={disabled} aria-label={label} onChange={(event) => onChange(event.target.value)} />
      <FieldSubmit label={submitLabel} disabled={disabled || !value.trim()} />
    </FieldShell>
  </form>;
}
