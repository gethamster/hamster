import type { ReactNode } from "react";
import "./list-row.css";
import "./detail-row.css";

/** Non-clickable list row for content with its own actions; avoids nested buttons. */
/** `panel` opens below the row across the content and action columns, for a row's expanded task. */
export function DetailRow({icon,title,meta,actions,children,panel}: {icon:ReactNode;title:ReactNode;meta?:ReactNode;actions?:ReactNode;children?:ReactNode;panel?:ReactNode}) {
 return <li className="detail-row"><span className="list-row-icon">{icon}</span><div className="detail-row-content"><div className="detail-row-heading"><span className="list-row-title">{title}</span></div>{meta && <div className="list-row-subtitle">{meta}</div>}{children && <div className="detail-row-body">{children}</div>}</div>{actions && <div className="detail-row-actions">{actions}</div>}{panel && <div className="detail-row-panel"><div className="detail-row-panel-card">{panel}</div></div>}</li>;
}
