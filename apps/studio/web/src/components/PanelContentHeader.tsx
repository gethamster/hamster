import type { ReactNode } from "react";
import { cn } from "cn";
import { useSettingsLayout } from "./SettingsLayout";
import "./panel-content-header.css";

/** `actions` sit together at the end of the header, however many there are. */
export function PanelContentHeader({ title, titleAccessory, tabs, actions }: { title: ReactNode; titleAccessory?: ReactNode; tabs?: ReactNode; actions?: ReactNode }) {
  const settings = useSettingsLayout();
  return <header className={cn("panel-content-header flex min-h-(--height-control) min-w-0 flex-wrap items-center justify-between gap-3", settings ? "sticky top-0 z-10 bg-surface-control" : "mb-6")}>
    <div className={cn("panel-content-heading flex min-w-0 items-center gap-3 [&>button]:shrink-0", tabs ? "self-center" : "self-start", !tabs && typeof title !== "string" && "flex-1")}>
      {typeof title === "string" ? <h2 className="panel-title-typography m-0">{title}</h2> : title}{titleAccessory}
    </div>
    {tabs && <div className="panel-content-tabs min-w-0 flex-1 pl-3">{tabs}</div>}
    {actions && <div className="panel-content-actions ml-auto flex max-w-full flex-wrap items-center justify-end gap-2 [&>.panel-add-action]:m-0">{actions}</div>}
  </header>;
}
