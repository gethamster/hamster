import type { ReactNode } from "react";
import { Button } from "@/components/ui/button";
import "./pinned-navigation-item.css";

export function NavigationHoverAction({label, onClick, children}: {label:string; onClick:()=>void; children:ReactNode}) {
  return <Button variant="ghost" size="icon-sm" className="nav-row-action pinned-nav-unpin" aria-label={label} onClick={onClick}>{children}</Button>;
}
