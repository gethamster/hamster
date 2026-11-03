import type { InputHTMLAttributes } from "react";
import { Search, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { FieldShell } from "./FieldShell";

/** `inputProps` lets a search drive a listbox (role, aria-activedescendant, onKeyDown). */
export function SearchInput({
  value,
  onChange,
  label,
  placeholder = label,
  inputProps,
}: {
  value: string;
  onChange: (value: string) => void;
  label: string;
  placeholder?: string;
  inputProps?: InputHTMLAttributes<HTMLInputElement>;
}) {
  return (
    <FieldShell compact className="search-input">
      <Search className="search-input-icon" size={15} aria-hidden="true" />
      <input
        {...inputProps}
        aria-label={label}
        placeholder={placeholder}
        value={value}
        onChange={(event) => onChange(event.target.value)}
      />
      {value && (
        <Button
          variant="ghost"
          size="icon"
          className="search-input-clear"
          aria-label="Clear search"
          onClick={() => onChange("")}
        >
          <X size={13} aria-hidden="true" />
        </Button>
      )}
    </FieldShell>
  );
}
