import type { ReactNode } from "react";
import "./panel-content-header.css";

/** `actions` sit together at the end of the header, however many there are. */
export function PanelContentHeader({ title, titleAccessory, actions }: { title: ReactNode; titleAccessory?: ReactNode; actions?: ReactNode }) {
  return <header className="panel-content-header"><div className="panel-content-heading" style={typeof title === "string" ? undefined : { flex: 1 }}>{typeof title === "string" ? <h2 className="panel-title-typography">{title}</h2> : title}{titleAccessory}</div>{actions && <div className="panel-content-actions">{actions}</div>}</header>;
}
