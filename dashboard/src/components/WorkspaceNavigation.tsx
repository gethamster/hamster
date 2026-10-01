import { useRef, useState } from "react";
import { Layers2, MessageCircle, PanelLeftOpen, Plus } from "lucide-react";
import { Button } from "@/components/ui/button";
import type { PinTarget } from "../PinButton";
import { pinKey } from "../pins.mjs";
import {
  readSidebarCollapsed,
  saveSidebarCollapsed,
  shouldCollapseSidebar,
} from "../sidebar-state.mjs";
import "./workspace-navigation.css";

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
  const [collapsed, setCollapsed] = useState(() => {
    try {
      return readSidebarCollapsed(window.localStorage);
    } catch {
      return false;
    }
  });
  const [storageError, setStorageError] = useState(false);
  const dragStart = useRef<number | null>(null);
  function changeCollapsed(value: boolean) {
    setCollapsed(value);
    try {
      setStorageError(!saveSidebarCollapsed(window.localStorage, value));
    } catch {
      setStorageError(true);
    }
  }
  return (
    <aside className="workspace-nav" data-collapsed={collapsed}>
      {collapsed ? (
        <Button
          className="nav-expand"
          variant="ghost"
          size="icon"
          aria-label="Open menu"
          title="Open menu"
          onClick={() => changeCollapsed(false)}
        >
          <Layers2 className="nav-logo-icon" size={21} aria-hidden="true" />
          <PanelLeftOpen
            className="nav-open-icon"
            size={21}
            aria-hidden="true"
          />
        </Button>
      ) : (
        <div className="nav-brand">
          <Layers2 size={21} aria-hidden="true" />
          <span>Foundry</span>
        </div>
      )}
      {!collapsed && (
        <div className="nav-content">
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
                        <span className="pin-description">
                          {pinDescription}
                        </span>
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
        </div>
      )}
      {storageError && (
        <span className="sr-only" role="status">
          Menu preference could not be saved in this browser.
        </span>
      )}
      {!collapsed && (
        <div
          className="nav-resize-handle"
          role="separator"
          tabIndex={0}
          aria-label="Resize menu"
          aria-orientation="vertical"
          aria-valuemin={0}
          aria-valuemax={1}
          aria-valuenow={1}
          aria-valuetext="Expanded. Drag left or press Left Arrow to close."
          onKeyDown={(event) => {
            if (event.key === "ArrowLeft" || event.key === "Home") {
              event.preventDefault();
              changeCollapsed(true);
              requestAnimationFrame(() =>
                document
                  .querySelector<HTMLButtonElement>(".nav-expand")
                  ?.focus(),
              );
            }
          }}
          onPointerDown={(event) => {
            if (event.button !== 0 || !event.isPrimary) return;
            dragStart.current = event.clientX;
            event.currentTarget.setPointerCapture(event.pointerId);
          }}
          onPointerUp={(event) => {
            if (
              dragStart.current !== null &&
              shouldCollapseSidebar(dragStart.current, event.clientX)
            )
              changeCollapsed(true);
            dragStart.current = null;
          }}
          onPointerCancel={() => {
            dragStart.current = null;
          }}
          onLostPointerCapture={() => {
            dragStart.current = null;
          }}
        />
      )}
    </aside>
  );
}
