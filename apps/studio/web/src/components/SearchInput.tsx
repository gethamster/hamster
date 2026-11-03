import { Search, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { FieldShell } from "./FieldShell";

export function SearchInput({
  value,
  onChange,
  label,
  autoFocus = false,
}: {
  value: string;
  onChange: (value: string) => void;
  label: string;
  autoFocus?: boolean;
}) {
  return (
    <FieldShell compact className="search-input">
      <Search className="search-input-icon" size={15} aria-hidden="true" />
      <input
        aria-label={label}
        placeholder="Search…"
        autoFocus={autoFocus}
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
