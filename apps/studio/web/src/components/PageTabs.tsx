import { useEffect, useRef, useState, type ReactNode } from "react";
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
  toolbar,
  actions,
  fill = false,
  scrollable = false,
}: {
  items: { value: T; label: ReactNode; disabled?: boolean }[];
  value: T;
  onChange: (value: T) => void;
  ariaLabel?: string;
  variant?: "segmented" | "tabs";
  children?: ReactNode;
  panels?: Partial<Record<T, ReactNode>>;
  /** Controls for the open tab, between the tabs and its content (the "tabs" variant). */
  toolbar?: ReactNode;
  actions?: ReactNode;
  /** The "tabs" variant fills its column: the tabs and toolbar stay put and only the open tab's content scrolls, as a
   * scroll region a shared `Table` keeps its header row at the top of. */
  fill?: boolean;
  /** Keep the tab strip on one scrollable row, reserving space for actions. */
  scrollable?: boolean;
}) {
  const strip = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!scrollable) return;
    const list = strip.current;
    const selected = list?.querySelector<HTMLElement>("[data-active]");
    if (!list || !selected) return;
    const viewport = list.getBoundingClientRect();
    const tab = selected.getBoundingClientRect();
    if (tab.left < viewport.left) list.scrollLeft -= viewport.left - tab.left;
    else if (tab.right > viewport.right) list.scrollLeft += tab.right - viewport.right;
  }, [scrollable, value]);
  if (variant === "tabs") {
    return (
      <Tabs.Root className={fill ? "flex min-h-0 flex-1 flex-col" : undefined} value={value} onValueChange={(next) => {
        const item = items.find((item) => item.value === next);
        if (item) onChange(item.value);
      }}>
        <div className="flex shrink-0 items-start gap-2">
          <Tabs.List ref={strip} className={`page-view-tabs min-w-0 flex-1${scrollable ? " page-view-tabs-scrollable" : ""}`} aria-label={ariaLabel} activateOnFocus>
            {items.map(item => <Tabs.Tab key={item.value} value={item.value} disabled={item.disabled}>{item.label}</Tabs.Tab>)}
          </Tabs.List>
          {actions && <div className="flex shrink-0 items-center gap-1">{actions}</div>}
        </div>
        {toolbar && <div className="shrink-0 pt-5">{toolbar}</div>}
        {items.map((item) => (
          panels ? <RetainedPanel key={item.value} value={item.value} active={item.value === value} fill={fill}>
            {panels[item.value]}
          </RetainedPanel> : <Tabs.Panel key={item.value} value={item.value} data-scroll-region={fill ? "" : undefined}
              className={fill ? "-mx-2 mt-4 flex min-h-0 flex-1 flex-col gap-5 overflow-auto px-2 [&[hidden]]:hidden" : "grid gap-5 pt-5"}>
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

function RetainedPanel({ value, active, fill, children }: { value: string; active: boolean; fill: boolean; children: ReactNode }) {
  const [visited, setVisited] = useState(active);
  useEffect(() => { if (active) setVisited(true); }, [active]);
  return <Tabs.Panel value={value} keepMounted data-scroll-region={fill ? "" : undefined}
    className={fill ? "-mx-2 mt-4 flex min-h-0 flex-1 flex-col gap-5 overflow-auto px-2 [&[hidden]]:hidden" : "grid gap-5 pt-5"}>
    {(active || visited) && children}
  </Tabs.Panel>;
}
