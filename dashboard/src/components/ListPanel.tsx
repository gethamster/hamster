import type { ComponentProps, ReactNode } from "react";
import { PageHeader } from "./PageHeader";
import "./list-panel.css";

type ListPanelProps = Omit<ComponentProps<typeof PageHeader>, "children"> & {
  filters?: ReactNode;
  children: ReactNode;
  className?: string;
};

export function ListPanel({ filters, children, className = "", ...header }: ListPanelProps) {
  return (
    <section className={`list-panel ${className}`} aria-label={header.title}>
      <PageHeader {...header} />
      {filters}
      <div className="list-panel-items">{children}</div>
    </section>
  );
}
