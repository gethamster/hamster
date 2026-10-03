import type { ReactNode } from "react";
import { Button } from "@/components/ui/button";

export function PageTabs<T extends string>({
  items,
  value,
  onChange,
  ariaLabel = "Views",
}: {
  items: { value: T; label: ReactNode; disabled?: boolean }[];
  value: T;
  onChange: (value: T) => void;
  ariaLabel?: string;
}) {
  return (
    <div className="page-tabs" role="group" aria-label={ariaLabel}>
      {items.map((item) => (
        <Button
          key={item.value}
          size="sm"
          variant={item.value === value ? "secondary" : "ghost"}
          aria-pressed={item.value === value}
          disabled={item.disabled}
          onClick={() => onChange(item.value)}
        >
          {item.label}
        </Button>
      ))}
    </div>
  );
}
