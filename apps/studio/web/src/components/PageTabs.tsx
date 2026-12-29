import { useEffect, useRef, useState, type ReactNode } from "react";
import { Tabs } from "@base-ui/react/tabs";
import { Button } from "@/components/ui/button";
import { cn } from "cn";
import { useSettingsLayout } from "./SettingsLayout";

export type PageTabsProps<T extends string> = {
  items: { value: T; label: ReactNode; disabled?: boolean }[];
  value: T;
  onChange: (value: T) => void;
  ariaLabel?: string;
  variant?: "segmented" | "tabs";
  children?: ReactNode;
  panels?: Partial<Record<T, ReactNode>>;
  toolbar?: ReactNode;
  actions?: ReactNode;
  /** Place the tab strip in the shared page or panel header, inside the same tab root. */
  renderHeader?: (tabs: ReactNode) => ReactNode;
  /** Keep the header and toolbar fixed while the active panel scrolls. */
  fill?: boolean;
  /** Keep the tab strip on one scrollable row, reserving space for actions. */
  scrollable?: boolean;
  panelClassName?: string;
};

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
  renderHeader,
  panelClassName,
}: PageTabsProps<T>) {
  const settings = useSettingsLayout();
  const strip = useRef<HTMLDivElement>(null);
  const scrolling = scrollable || !!renderHeader;
  useEffect(() => {
    if (!scrolling) return;
    const list = strip.current;
    if (!list) return;
    const revealSelected = () => {
      const selected = list.querySelector<HTMLElement>("[data-active]");
      if (!selected) return;
      const viewport = list.getBoundingClientRect();
      const tab = selected.getBoundingClientRect();
      if (tab.left < viewport.left) list.scrollLeft -= viewport.left - tab.left;
      else if (tab.right > viewport.right) list.scrollLeft += tab.right - viewport.right;
    };
    revealSelected();
    const observer = new ResizeObserver(revealSelected);
    observer.observe(list);
    return () => observer.disconnect();
  }, [scrolling, value]);
  if (variant === "tabs") {
    const actionBar = actions && <div className="flex shrink-0 items-center gap-1">{actions}</div>;
    const panelClasses = cn(fill ? `-mx-2 flex min-h-0 flex-1 flex-col gap-5 overflow-auto px-2${renderHeader ? "" : " mt-4"}` : `grid gap-5${renderHeader && !settings ? "" : " pt-5"}`, "[&[inert]]:hidden [&[hidden]]:hidden", panelClassName);
    const toolbarClasses = cn("shrink-0", renderHeader ? !fill && `grid gap-5 ${settings ? "pt-5" : "mb-5"}` : "pt-5");
    if (items.length < 2) {
      const only = items.find(item => item.value === value);
      return (
        <div className={fill ? "flex min-h-0 min-w-0 flex-1 flex-col" : "min-w-0"}>
          {renderHeader ? renderHeader(actionBar) : actionBar}
          {toolbar && <div className={toolbarClasses}>{toolbar}</div>}
          {only && <div data-scroll-region={fill ? "" : undefined} className={panelClasses}>{panels ? panels[only.value] : children}</div>}
        </div>
      );
    }
    const tabStrip = <div className="flex min-w-0 items-center gap-2">
      <Tabs.List ref={strip} className={`page-view-tabs min-w-0 flex-1${scrolling ? " page-view-tabs-scrollable" : ""}`} aria-label={ariaLabel} activateOnFocus>
        {items.map(item => <Tabs.Tab key={item.value} value={item.value} disabled={item.disabled}>{item.label}</Tabs.Tab>)}
      </Tabs.List>
      {actionBar}
    </div>;
    return (
      <Tabs.Root className={fill ? "flex min-h-0 min-w-0 flex-1 flex-col" : "min-w-0"} value={value} onValueChange={(next) => {
        const item = items.find((item) => item.value === next);
        if (item) onChange(item.value);
      }}>
        {renderHeader ? renderHeader(tabStrip) : <div className="shrink-0">{tabStrip}</div>}
        {toolbar && <div className={toolbarClasses}>{toolbar}</div>}
        {items.map((item) => (
          panels ? <RetainedPanel key={item.value} value={item.value} active={item.value === value} fill={fill} className={panelClasses}>
            {panels[item.value]}
          </RetainedPanel> : <Tabs.Panel key={item.value} value={item.value} data-scroll-region={fill ? "" : undefined}
              className={panelClasses}>
              {item.value === value ? children : null}
            </Tabs.Panel>
        ))}
      </Tabs.Root>
    );
  }
  return (
    <div className={cn("page-tabs", !settings && "my-4 -ms-3")} role="group" aria-label={ariaLabel}>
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

function RetainedPanel({ value, active, fill, className, children }: { value: string; active: boolean; fill: boolean; className: string; children: ReactNode }) {
  const [visited, setVisited] = useState(active);
  useEffect(() => { if (active) setVisited(true); }, [active]);
  return <Tabs.Panel value={value} keepMounted data-scroll-region={fill ? "" : undefined}
    className={className}>
    {(active || visited) && children}
  </Tabs.Panel>;
}
