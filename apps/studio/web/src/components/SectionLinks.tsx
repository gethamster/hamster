import type { ReactNode } from "react";

/** Sibling pages of one Settings page, shown as its header tabs. Each is its own address, so the strip is
 * navigation (`aria-current`), not a tab list; it reuses the tab strip's look. */
export function SectionLinks<T extends string>({ ariaLabel, items, value, onChange }: {
  ariaLabel: string;
  items: { value: T; label: ReactNode }[];
  value: T;
  onChange: (value: T) => void;
}) {
  if (items.length < 2) return null;
  return <nav aria-label={ariaLabel} className="page-view-tabs min-w-0">
    {items.map(item => <button key={item.value} type="button" data-active={item.value === value ? "" : undefined}
      aria-current={item.value === value ? "page" : undefined} onClick={() => onChange(item.value)}>{item.label}</button>)}
  </nav>;
}
