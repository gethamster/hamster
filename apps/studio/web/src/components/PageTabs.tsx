import { useEffect, useState, type ReactNode } from "react";
import { Tabs } from "@base-ui/react/tabs";
import { Button } from "@/components/ui/button";

export function PageTabs<T extends string>({
  items,
  value,
  onChange,
  ariaLabel = "Views",
  variant = "segmented",
  children,
  panels,
}: {
  items: { value: T; label: ReactNode; disabled?: boolean }[];
  value: T;
  onChange: (value: T) => void;
  ariaLabel?: string;
  variant?: "segmented" | "tabs";
  children?: ReactNode;
  panels?: Partial<Record<T, ReactNode>>;
}) {
  if (variant === "tabs") {
    return (
      <Tabs.Root value={value} onValueChange={(next) => {
        const item = items.find((item) => item.value === next);
        if (item) onChange(item.value);
      }}>
        <Tabs.List className="page-view-tabs" aria-label={ariaLabel} activateOnFocus>
          {items.map((item) => (
            <Tabs.Tab key={item.value} value={item.value} disabled={item.disabled}>
              {item.label}
            </Tabs.Tab>
          ))}
        </Tabs.List>
        {items.map((item) => (
          panels ? <RetainedPanel key={item.value} value={item.value} active={item.value === value}>
            {panels[item.value]}
          </RetainedPanel> : <Tabs.Panel key={item.value} value={item.value} className="grid gap-5 pt-5">
              {item.value === value ? children : null}
            </Tabs.Panel>
        ))}
      </Tabs.Root>
    );
  }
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

function RetainedPanel({ value, active, children }: { value: string; active: boolean; children: ReactNode }) {
  const [visited, setVisited] = useState(active);
  useEffect(() => { if (active) setVisited(true); }, [active]);
  return <Tabs.Panel value={value} keepMounted className="grid gap-5 pt-5">
    {(active || visited) && children}
  </Tabs.Panel>;
}
