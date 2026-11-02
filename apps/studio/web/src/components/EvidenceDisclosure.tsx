import type { ReactNode } from "react";
import { ChevronRight } from "lucide-react";
import "./detail-row.css";
export function EvidenceDisclosure({label="Evidence",open,children}: {label?:string;open?:boolean;children:ReactNode}) {
 return <details className="evidence-disclosure" open={open}><summary><ChevronRight size={14} aria-hidden="true"/>{label}</summary><div>{children}</div></details>;
}
