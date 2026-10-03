import type { ReactNode } from "react";
import { Menu } from "@base-ui/react/menu";
import "./action-menu.css";

export function ActionMenuContent({ children, label, className = "" }: {
  children: ReactNode;
  label: string;
  className?: string;
}) {
  return <Menu.Portal>
    <Menu.Positioner side="top" align="start" sideOffset={10} className="action-menu-positioner">
      <Menu.Popup className={`action-menu ${className}`} aria-label={label}>
        {children}
      </Menu.Popup>
    </Menu.Positioner>
  </Menu.Portal>;
}
