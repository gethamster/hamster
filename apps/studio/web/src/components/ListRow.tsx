import type { ReactNode } from "react";
import { Button } from "@/components/ui/button";
import "./list-row.css";

export function ListRow({ icon, title, subtitle, trailing, onClick, href, singleLine = false }: {
  icon: ReactNode;
  title: string;
  subtitle?: string;
  trailing?: ReactNode;
  onClick?: () => void;
  href?: string;
  singleLine?: boolean;
}) {
  return (
    <Button variant="ghost" className={`list-row${singleLine ? " list-row-single-line" : ""}`} onClick={onClick}
      {...(href ? { render: <a href={href} target="_blank" rel="noreferrer" />, nativeButton: false } : {})}>
      <span className="list-row-icon">{icon}</span>
      <span className="list-row-content">
        <span className="list-row-title" dir="auto">{title}</span>
        {subtitle && <span className="list-row-subtitle" dir="auto" title={typeof subtitle === "string" ? subtitle : undefined}>{subtitle}</span>}
      </span>
      {trailing && <span className="list-row-trailing">{trailing}</span>}
    </Button>
  );
}
