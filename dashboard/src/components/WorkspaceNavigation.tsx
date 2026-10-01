import { ResizeHandle } from "./ResizeHandle";
import { useLayoutEffect, useRef, useState } from "react";
import { Layers2, MessageCircle, PanelLeftOpen, Plus } from "lucide-react";
import { Button } from "@/components/ui/button";
import type { PinTarget } from "../PinButton";
import { pinKey } from "../pins.mjs";
import {
  readSidebarCollapsed,
  saveSidebarCollapsed,
  sidebarWidth,
  sidebarDragWidth,
  sidebarPointerOutcome,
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
  const navigation = useRef<HTMLElement>(null);
  const dragStart = useRef<{
    pointer: number;
    x: number;
    y: number;
    width: number;
    collapsed: boolean;
    maxDistance: number;
  } | null>(null);
  const suppressPointerClick = useRef(false);
  const [dragWidth, setDragWidth] = useState<number | null>(null);
  const width = dragWidth ?? sidebarWidth(collapsed);
  const dragging = dragWidth !== null;
  const showContent = !collapsed || (dragging && width > 96);
  useLayoutEffect(() => {
    const shell = navigation.current?.closest<HTMLElement>(".has-navigation");
    shell?.style.setProperty("--sidebar-width", `${width}px`);
    shell?.setAttribute("data-menu-dragging", String(dragging));
  }, [width, dragging]);
  useLayoutEffect(() => {
    const shell = navigation.current?.closest<HTMLElement>(".has-navigation");
    return () => {
      shell?.style.removeProperty("--sidebar-width");
      shell?.removeAttribute("data-menu-dragging");
    };
  }, []);
  function cancelDrag() {
    if (dragStart.current) suppressPointerClick.current = true;
    dragStart.current = null;
    setDragWidth(null);
  }
  function changeCollapsed(value: boolean) {
    setCollapsed(value);
    try {
      setStorageError(!saveSidebarCollapsed(window.localStorage, value));
    } catch {
      setStorageError(true);
    }
  }
  return (
    <aside
      ref={navigation}
      className="workspace-nav"
      data-collapsed={collapsed}
      data-dragging={dragging}
    >
      {!showContent ? (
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
      {showContent && (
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
      <ResizeHandle
        active={dragging}
        className="nav-resize-handle"
        role="separator"
        tabIndex={0}
        aria-label="Resize menu"
        aria-orientation="vertical"
        aria-valuemin={64}
        aria-valuemax={208}
        aria-valuenow={Math.round(width)}
        aria-valuetext={
          collapsed
            ? "Collapsed. Click, drag right, or press Enter to open."
            : "Expanded. Click, drag left, or press Enter to close."
        }
        onKeyDown={(event) => {
          if (event.key === "Escape") {
            event.preventDefault();
            cancelDrag();
          } else if (event.key === "Enter" || event.key === " ") {
            event.preventDefault();
            if (event.repeat) return;
            cancelDrag();
            changeCollapsed(!collapsed);
          } else if (
            ["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)
          ) {
            event.preventDefault();
            cancelDrag();
            changeCollapsed(event.key === "ArrowLeft" || event.key === "Home");
          }
        }}
        onClick={(event) => {
          // Pointer gestures settle on release; their following click must not toggle twice.
          if (event.detail > 0 && suppressPointerClick.current) return;
          changeCollapsed(!collapsed);
        }}
        onPointerDown={(event) => {
          if (event.button !== 0 || !event.isPrimary) return;
          event.preventDefault();
          event.currentTarget.focus();
          suppressPointerClick.current = false;
          dragStart.current = {
            pointer: event.pointerId,
            x: event.clientX,
            y: event.clientY,
            width,
            collapsed,
            maxDistance: 0,
          };
          setDragWidth(width);
          event.currentTarget.setPointerCapture(event.pointerId);
        }}
        onPointerMove={(event) => {
          const start = dragStart.current;
          if (start?.pointer === event.pointerId) {
            dragStart.current = {
              ...start,
              maxDistance: Math.max(
                start.maxDistance,
                Math.hypot(event.clientX - start.x, event.clientY - start.y),
              ),
            };
            setDragWidth(sidebarDragWidth(start.width, start.x, event.clientX));
          }
        }}
        onPointerUp={(event) => {
          const start = dragStart.current;
          if (!start || start.pointer !== event.pointerId) return;
          const displacement = event.clientX - start.x;
          const distance = Math.max(
            start.maxDistance,
            Math.hypot(displacement, event.clientY - start.y),
          );
          cancelDrag();
          changeCollapsed(
            sidebarPointerOutcome(start.collapsed, displacement, distance),
          );
        }}
        onPointerCancel={(event) => {
          if (dragStart.current?.pointer === event.pointerId) cancelDrag();
        }}
        onLostPointerCapture={(event) => {
          if (dragStart.current?.pointer === event.pointerId) cancelDrag();
        }}
      />
    </aside>
  );
}
