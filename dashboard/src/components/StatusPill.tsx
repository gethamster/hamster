import type { ReactNode } from "react";
import "./detail-row.css";
export function StatusPill({children}: {children:ReactNode}) {
 return <span className="status-pill">{children}</span>;
}
