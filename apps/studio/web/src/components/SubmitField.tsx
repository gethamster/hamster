import type { InputHTMLAttributes } from "react";
import { FieldShell, FieldSubmit, useFieldError } from "./FieldShell";

export function SubmitField({ value, onChange, onSubmit, label, submitLabel, disabled = false, error, ...inputProps }: {
  value: string;
  onChange: (value: string) => void;
  onSubmit: () => void;
  label: string;
  submitLabel: string;
  disabled?: boolean;
  /** The server's rejection of the last submission, shown under the field and linked to it. */
  error?: string;
} & Omit<InputHTMLAttributes<HTMLInputElement>, "value" | "onChange" | "onSubmit" | "aria-label">) {
  const fieldError = useFieldError(error);
  return <form className="field-form" onSubmit={(event) => {
    event.preventDefault();
    if (!disabled && value.trim()) onSubmit();
  }}>
    <FieldShell>
      <input {...inputProps} value={value} disabled={disabled} aria-label={label} aria-invalid={error ? true : undefined} aria-describedby={fieldError.describedBy(inputProps["aria-describedby"])} onChange={(event) => onChange(event.target.value)} />
      <FieldSubmit label={submitLabel} disabled={disabled || !value.trim()} />
    </FieldShell>
    {fieldError.alert}
  </form>;
}
