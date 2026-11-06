import type { ReactNode } from "react";
import { Button } from "@/components/ui/button";
import "./list-row.css";

/** `subtitleLead` sits before the subtitle's text, such as a person's avatar; `subtitleName` is what a screen reader
 * says for the subtitle when it differs from the text. */
export function ListRow({ icon, title, subtitle, subtitleLead, subtitleName, trailing, onClick, href, singleLine = false }: {
  icon: ReactNode;
  title: string;
  subtitle?: string;
  subtitleLead?: ReactNode;
  subtitleName?: string;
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
        {subtitle && <span className={`list-row-subtitle${subtitleLead ? " list-row-subtitle-lead" : ""}`} dir="auto" title={subtitle}>
          {subtitleLead}
          {subtitleLead || subtitleName ? <span className="list-row-subtitle-text" aria-hidden={subtitleName ? true : undefined}>{subtitle}</span> : subtitle}
          {subtitleName && <span className="sr-only">{subtitleName}</span>}
        </span>}
      </span>
      {trailing && <span className="list-row-trailing">{trailing}</span>}
    </Button>
  );
}
