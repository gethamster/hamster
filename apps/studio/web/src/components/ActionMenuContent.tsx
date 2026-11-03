import type { ReactNode } from "react";
import { Menu } from "@base-ui/react/menu";
import { overlayPositioning } from "./overlay";
import "./overlay.css";
import "./action-menu.css";

export function ActionMenuContent({ children, label, className = "", side = "top", align = "start" }: {
  children: ReactNode;
  label: string;
  className?: string;
  side?: "top" | "bottom";
  align?: "start" | "end";
}) {
  return <Menu.Portal>
    <Menu.Positioner side={side} align={align} {...overlayPositioning} className="action-menu-positioner">
      <Menu.Popup className={`overlay-surface action-menu ${className}`} aria-label={label}>
        {children}
      </Menu.Popup>
    </Menu.Positioner>
  </Menu.Portal>;
}
