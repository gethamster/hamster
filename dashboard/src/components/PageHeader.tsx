import "./page-header.css";
import type { ReactNode, Ref } from "react";

export function PageHeader({
  title,
  subtitle,
  count,
  actions,
  titleRef,
  children,
}: {
  title: string;
  subtitle?: ReactNode;
  count?: number;
  actions?: ReactNode;
  titleRef?: Ref<HTMLHeadingElement>;
  children?: ReactNode;
}) {
  return (
    <header className="page-header">
      <div className="page-header-row">
        <div className="page-heading">
          <h1 ref={titleRef} tabIndex={titleRef ? -1 : undefined}>
            {title}
          </h1>
          {count !== undefined && <span className="page-count">{count}</span>}
        </div>
        {actions && <div className="page-actions">{actions}</div>}
      </div>
      {subtitle && <div className="page-subtitle">{subtitle}</div>}
      {children}
    </header>
  );
}
