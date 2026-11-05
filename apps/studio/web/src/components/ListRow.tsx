import type { ReactNode } from "react";
import { Button } from "@/components/ui/button";
import "./list-row.css";

/** `subtitleLines` lets the subtitle wrap to two lines before it ends in an ellipsis (one by default). A subtitle that
 * isn't plain text names its hover title in `subtitleTitle`. */
export function ListRow({ icon, title, subtitle, subtitleTitle, subtitleLines = 1, trailing, onClick, href, singleLine = false }: {
  icon: ReactNode;
  title: string;
  subtitle?: ReactNode;
  subtitleTitle?: string;
  subtitleLines?: 1 | 2;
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
        {subtitle && <span className={`list-row-subtitle${subtitleLines === 2 ? " list-row-subtitle-2" : ""}`} dir="auto"
          title={subtitleTitle ?? (typeof subtitle === "string" ? subtitle : undefined)}>{subtitle}</span>}
      </span>
      {trailing && <span className="list-row-trailing">{trailing}</span>}
    </Button>
  );
}
