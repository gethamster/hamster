import type { ReactNode } from "react";
import { Button } from "@/components/ui/button";
import "./list-row.css";

export function ListRow({ icon, title, subtitle, trailing, onClick }: {
  icon: ReactNode;
  title: string;
  subtitle?: string;
  trailing?: ReactNode;
  onClick: () => void;
}) {
  return (
    <Button variant="ghost" className="list-row" onClick={onClick}>
      <span className="list-row-icon">{icon}</span>
      <span className="list-row-content">
        <span className="list-row-title">{title}</span>
        {subtitle && <span className="list-row-subtitle">{subtitle}</span>}
      </span>
      {trailing && <span className="list-row-trailing">{trailing}</span>}
    </Button>
  );
}
