import { NavigationHoverAction } from "./NavigationHoverAction";
import { PinOff } from "lucide-react";
import { Button } from "@/components/ui/button";
import "./pinned-navigation-item.css";

export function PinnedNavigationItem({ title, description, tooltip, active, onOpen, onUnpin }: {
  title: string;
  description?: string;
  tooltip?: string;
  active: boolean;
  onOpen: () => void;
  onUnpin: () => void;
}) {
  return (
    <div className="pinned-nav-item" data-active={active}>
      <Button variant={active ? "secondary" : "ghost"}
        aria-current={active ? "page" : undefined} aria-label={tooltip || title} title={tooltip || title}
        className={description ? "nav-row pinned-nav-open record-pin" : "nav-row pinned-nav-open"}
        onClick={onOpen}>
        <span className="pin-copy">
          <span className="pin-label" dir="auto">{title}</span>
          {description && <span className="pin-description">{description}</span>}
        </span>
      </Button>
      <NavigationHoverAction label={`Unpin ${title}`} onClick={onUnpin}>
        <PinOff size={16} aria-hidden="true" />
      </NavigationHoverAction>
    </div>
  );
}
