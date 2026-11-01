import { HamsterLogo } from "./HamsterLogo";
import { AccountMenu } from "./AccountMenu";
import { PinnedNavigationItem } from "./PinnedNavigationItem";
import { ResizeHandle } from "./ResizeHandle";
import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import {
  Library,
  Mail,
  Menu,
  X,
  MessagesSquare,
  MessageCircle,
  PanelLeftOpen,
  Plus,
} from "lucide-react";
import { Dialog } from "@base-ui/react/dialog";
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
  threadsActive,
  pins,
  onNewThread,
  onSystem,
  onThreads,
  onOpenPin,
  onUnpin,
  onSettings,
  onKnowledge,
  onEmail,
  orgId,
  onOrganizationChange,
}: {
  creating: boolean;
  systemActive: boolean;
  threadsActive: boolean;
  pins: {
    target: PinTarget;
    title: string;
    description: string;
    active: boolean;
  }[];
  onSettings: () => void;
  onKnowledge?: () => void;
  onEmail?: () => void;
  orgId: string;
  onOrganizationChange: (id: string) => void;
  onNewThread: () => void;
  onSystem: () => void;
  onThreads: () => void;
  onOpenPin: (target: PinTarget) => void;
  onUnpin: (target: PinTarget) => void;
}) {
  const mobileMenuId = useId();
  const mobileTrigger = useRef<HTMLButtonElement>(null);
  const [mobileOpen, setMobileOpen] = useState(false);
  useEffect(() => {
    const media = window.matchMedia("(max-width: 800px)");
    const closeOnDesktop = () => {
      if (!media.matches) setMobileOpen(false);
    };
    media.addEventListener("change", closeOnDesktop);
    return () => media.removeEventListener("change", closeOnDesktop);
  }, []);
  function navigate(action: () => void) {
    setMobileOpen(false);
    action();
  }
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
  const navigationContent = (compact = false) => (
    <div className={`nav-content${compact ? " nav-content-compact" : ""}`}>
      <nav aria-label="Chief" className="system-navigation">
        <Button
          aria-label="Chief"
          title={compact ? "Chief" : undefined}
          variant={systemActive ? "secondary" : "ghost"}
          aria-current={systemActive ? "page" : undefined}
          onClick={() => {
            navigate(onSystem);
          }}
        >
          <MessageCircle size={17} />
          {!compact && "Chief"}
        </Button>
        {onEmail && <Button aria-label="Email requests" title={compact ? "Email requests" : undefined} variant="ghost" onClick={() => navigate(onEmail)}><Mail size={18} aria-hidden="true" />{!compact && <span>Email requests</span>}</Button>}
      </nav>
      <nav aria-label="Threads" className="nav-title-row" data-active={threadsActive || undefined}>
        <Button
          aria-label="Threads"
          title={compact ? "Threads" : undefined}
          className="nav-threads"
          variant={threadsActive ? "secondary" : "ghost"}
          aria-current={threadsActive ? "page" : undefined}
          onClick={() => navigate(onThreads)}
        >
          <MessagesSquare size={17} aria-hidden="true" />
          {!compact && "Threads"}
        </Button>
        {!compact && (
        <Button
          variant={creating ? "secondary" : "ghost"}
          size="icon"
          className="nav-new-thread"
          aria-label="New thread"
          title="New thread"
          onClick={() => {
            navigate(onNewThread);
          }}
        >
          <Plus size={17} />
        </Button>
        )}
      </nav>
      {onKnowledge && <nav aria-label="Knowledge" className="nav-title-row">
        <Button
          aria-label="Knowledge"
          title={compact ? "Knowledge" : undefined}
          variant="ghost"
          onClick={() => navigate(onKnowledge)}
        >
          <Library size={17} aria-hidden="true" />
          {!compact && "Knowledge"}
        </Button>
      </nav>}
      {!compact && <nav aria-label="Workspace">
        {pins.map(({ target, title, description, active }) => (
          <PinnedNavigationItem
            key={pinKey(target)}
            title={title}
            description={description}
            active={active}
            tooltip={target.title}
            onOpen={() => navigate(() => onOpenPin(target))}
            onUnpin={() => onUnpin(target)}
          />
        ))}
      </nav>}
    </div>
  );
  const accountMenu = <AccountMenu orgId={orgId}
    onOrganizationChange={id => navigate(() => onOrganizationChange(id))}
    onSettings={() => navigate(onSettings)} />;
  return (
    <aside
      ref={navigation}
      className="workspace-nav"
      data-collapsed={collapsed}
      data-dragging={dragging}
    >
      <div className="mobile-navigation-header">
        <Button
          ref={mobileTrigger}
          variant="ghost"
          size="icon"
          aria-label="Open navigation"
          aria-haspopup="dialog"
          aria-controls={mobileOpen ? mobileMenuId : undefined}
          aria-expanded={mobileOpen}
          onClick={() => setMobileOpen(true)}
        >
          <Menu size={20} />
        </Button>
        <div className="nav-brand">
          <HamsterLogo width={21} height={20} aria-hidden="true" />
          <span>Studio</span>
        </div>
        <Button
          variant={creating ? "secondary" : "ghost"}
          size="icon"
          aria-label="New thread"
          onClick={() => navigate(onNewThread)}
        >
          <Plus size={19} />
        </Button>
      </div>
      <Dialog.Root open={mobileOpen} onOpenChange={setMobileOpen}>
        <Dialog.Portal>
          <Dialog.Backdrop className="mobile-navigation-backdrop" />
          <Dialog.Popup
            id={mobileMenuId}
            className="workspace-nav mobile-navigation-drawer"
            finalFocus={mobileTrigger}
          >
            <div className="mobile-navigation-drawer-header">
              <Dialog.Title className="nav-brand">
                <HamsterLogo width={21} height={20} aria-hidden="true" />Studio
              </Dialog.Title>
              <Dialog.Close
                render={<Button variant="ghost" size="icon" aria-label="Close navigation" />}
              >
                <X size={20} />
              </Dialog.Close>
            </div>
            {navigationContent()}
            {accountMenu}
          </Dialog.Popup>
        </Dialog.Portal>
      </Dialog.Root>
      <div className="desktop-navigation">
        {!showContent ? (
          <div className="nav-brand-compact">
          <Button
            className="nav-expand"
            variant="ghost"
            size="icon"
            aria-label="Open menu"
            title="Open menu"
            onClick={() => changeCollapsed(false)}
          >
            <HamsterLogo className="nav-logo-icon" width={21} height={20} aria-hidden="true" />
            <PanelLeftOpen
              className="nav-open-icon"
              size={21}
              aria-hidden="true"
            />
          </Button>
          </div>
        ) : (
          <div className="nav-brand">
            <HamsterLogo width={21} height={20} aria-hidden="true" />
            <span>Studio</span>
          </div>
        )}
        {navigationContent(!showContent)}
        {accountMenu}
      </div>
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
