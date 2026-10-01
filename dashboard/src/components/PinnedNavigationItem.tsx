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
        aria-current={active ? "page" : undefined} title={tooltip}
        className={description ? "pinned-nav-open record-pin" : "pinned-nav-open"}
        onClick={onOpen}>
        <span className="pin-copy">
          <span className="pin-label">{title}</span>
          {description && <span className="pin-description">{description}</span>}
        </span>
      </Button>
      <Button variant="ghost" size="icon-sm" className="pinned-nav-unpin"
        aria-label={`Unpin ${title}`} title="Unpin from menu" onClick={onUnpin}>
        <PinOff size={16} aria-hidden="true" />
      </Button>
    </div>
  );
}
