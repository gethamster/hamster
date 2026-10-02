import type { ReactNode } from "react";
import "./panel-content-header.css";

export function PanelContentHeader({ title, titleAccessory, actions }: { title: string; titleAccessory?: ReactNode; actions?: ReactNode }) {
  return <header className="panel-content-header"><div className="panel-content-heading"><h2 className="panel-title-typography">{title}</h2>{titleAccessory}</div>{actions}</header>;
}
