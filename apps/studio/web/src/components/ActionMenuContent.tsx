import type { ReactNode } from "react";
import { Menu } from "@base-ui/react/menu";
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
    <Menu.Positioner side={side} align={align} sideOffset={4} collisionPadding={16} className="action-menu-positioner">
      <Menu.Popup className={`action-menu ${className}`} aria-label={label}>
        {children}
      </Menu.Popup>
    </Menu.Positioner>
  </Menu.Portal>;
}
