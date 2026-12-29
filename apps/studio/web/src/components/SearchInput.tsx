import { useRef, type InputHTMLAttributes } from "react";
import { Search, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { FieldShell } from "./FieldShell";
import type { ComponentProps, ReactNode } from "react";

/** `inputProps` lets a search drive a listbox (role, aria-activedescendant, onKeyDown). */
export function SearchInput({
  value,
  onChange,
  label,
  autoFocus = false,
  inputProps,
  renderInput = props => <input {...props} />,
}: {
  value: string;
  onChange: (value: string) => void;
  label: string;
  autoFocus?: boolean;
  inputProps?: InputHTMLAttributes<HTMLInputElement>;
  renderInput?: (props: ComponentProps<"input">) => ReactNode;
}) {
  // Clearing unmounts the clear button, so hand focus back to the input it was clearing.
  const input = useRef<HTMLInputElement>(null);
  return (
    <FieldShell compact className="search-input">
      <Search className="search-input-icon" size={15} aria-hidden="true" />
      {renderInput({ ...inputProps, "aria-label": label, placeholder: "Search", autoFocus, value, ref: input,
        onChange: event => onChange(event.target.value) })}
      {value && (
        <Button
          variant="ghost"
          size="icon"
          className="search-input-clear"
          aria-label="Clear search"
          disabled={inputProps?.disabled}
          onClick={() => { onChange(""); input.current?.focus(); }}
        >
          <X size={13} aria-hidden="true" />
        </Button>
      )}
    </FieldShell>
  );
}
