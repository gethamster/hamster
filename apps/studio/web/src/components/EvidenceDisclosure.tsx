import type { ReactNode } from "react";
import { ChevronRight } from "lucide-react";
import "./detail-row.css";
export function EvidenceDisclosure({label="Evidence",children}: {label?:string;children:ReactNode}) {
 return <details className="evidence-disclosure"><summary><ChevronRight size={14} aria-hidden="true"/>{label}</summary><div>{children}</div></details>;
}
