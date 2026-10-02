import type { ReactNode } from "react";
import "./panel-content-header.css";

export function PanelContentHeader({ title, actions }: { title: string; actions?: ReactNode }) {
  return <header className="panel-content-header"><h2 className="panel-title-typography">{title}</h2>{actions}</header>;
}
