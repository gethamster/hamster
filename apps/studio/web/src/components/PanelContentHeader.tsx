import type { ReactNode } from "react";
import "./panel-content-header.css";

/** `actions` sit together at the end of the header, however many there are. */
export function PanelContentHeader({ title, titleAccessory, tabs, actions }: { title: ReactNode; titleAccessory?: ReactNode; tabs?: ReactNode; actions?: ReactNode }) {
  return <header className="panel-content-header"><div className="panel-content-heading" style={{ flex: typeof title === "string" ? undefined : 1, alignSelf: tabs ? "center" : undefined }}>{typeof title === "string" ? <h2 className="panel-title-typography">{title}</h2> : title}{titleAccessory}</div>{tabs && <div className="min-w-0 flex-1 pl-3">{tabs}</div>}{actions && <div className="panel-content-actions">{actions}</div>}</header>;
}
