import { Layers2, MessageCircle, Plus } from "lucide-react";
import { Button } from "@/components/ui/button";
import type { PinTarget } from "../PinButton";
import { pinKey } from "../pins.mjs";

export function WorkspaceNavigation({
  creating,
  systemActive,
  moreActive,
  pins,
  onNewThread,
  onSystem,
  onMore,
  onOpenPin,
}: {
  creating: boolean;
  systemActive: boolean;
  moreActive: boolean;
  pins: {
    target: PinTarget;
    title: string;
    description: string;
    active: boolean;
  }[];
  onNewThread: () => void;
  onSystem: () => void;
  onMore: () => void;
  onOpenPin: (target: PinTarget) => void;
}) {
  return (
    <aside className="workspace-nav">
      <div className="nav-brand">
        <Layers2 size={21} aria-hidden="true" />
        <span>Foundry</span>
      </div>
      <div className="nav-title-row">
        <h2 className="nav-heading">THREADS</h2>
        <Button
          variant={creating ? "secondary" : "ghost"}
          size="icon"
          aria-label="New thread"
          title="New thread"
          onClick={() => {
            onNewThread();
          }}
        >
          <Plus size={17} />
        </Button>
      </div>
      <nav aria-label="Workspace">
        <Button
          variant={systemActive ? "secondary" : "ghost"}
          aria-current={systemActive ? "page" : undefined}
          onClick={() => {
            onSystem();
          }}
        >
          <MessageCircle size={17} />
          System
        </Button>
        {pins.map(
          ({
            target,
            title: pinTitle,
            description: pinDescription,
            active,
          }) => {
            const pinnedRecord = Boolean(pinDescription);
            return (
              <Button
                key={pinKey(target)}
                variant={active ? "secondary" : "ghost"}
                aria-current={active ? "page" : undefined}
                title={target.title}
                className={pinnedRecord ? "record-pin" : undefined}
                onClick={() => onOpenPin(target)}
              >
                <span className="pin-copy">
                  <span className="pin-label">{pinTitle}</span>
                  {pinDescription && (
                    <span className="pin-description">{pinDescription}</span>
                  )}
                </span>
              </Button>
            );
          },
        )}
        <Button
          variant={moreActive ? "secondary" : "ghost"}
          aria-current={moreActive ? "page" : undefined}
          onClick={() => {
            onMore();
          }}
        >
          More
        </Button>
      </nav>
    </aside>
  );
}
