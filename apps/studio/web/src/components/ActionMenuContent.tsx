import type { ReactNode } from "react";
import { Menu } from "@base-ui/react/menu";
import { overlayPositioning } from "./overlay";
import "./overlay.css";
import "./action-menu.css";

/** `error` is an action's inline failure. It is pinned to the top of the menu, so it stays in view however far the rows scroll. */
export function ActionMenuContent({ children, label, className = "", side = "top", align = "start", error }: {
  children: ReactNode;
  label: string;
  className?: string;
  side?: "top" | "bottom";
  align?: "start" | "end";
  error?: string;
}) {
  return <Menu.Portal>
    <Menu.Positioner side={side} align={align} {...overlayPositioning} className="action-menu-positioner">
      <Menu.Popup className={`overlay-surface action-menu ${className}`} aria-label={label}>
        {error && <p className="action-menu-error" role="alert">{error}</p>}
        {children}
      </Menu.Popup>
    </Menu.Positioner>
  </Menu.Portal>;
}
