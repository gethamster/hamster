import { HamsterLogo } from "./HamsterLogo";
import { AccountMenu } from "./AccountMenu";
import { PinnedNavigationItem } from "./PinnedNavigationItem";
import { ResizeHandle } from "./ResizeHandle";
import { ProjectPicker } from "./ProjectPicker";
import { useContext, useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import {
  Library,
  Activity,
  Package,
  Plug,
  X,
  MessagesSquare,
  MessageCircle,
} from "lucide-react";
import { Dialog } from "@base-ui/react/dialog";
import { Button } from "@/components/ui/button";
import { Item } from "@/components/ui/item";
import { preferenceSaved } from "../run-action";
import type { PinTarget } from "../PinButton";
import { pinKey } from "../pins.mjs";
import { PRODUCT_NAME } from "../product-name.mjs";
import {
  readSidebarCollapsed,
  saveSidebarCollapsed,
  sidebarWidth,
  sidebarDragWidth,
  sidebarPointerOutcome,
  SIDEBAR_COLLAPSED_WIDTH,
  SIDEBAR_EXPANDED_WIDTH,
} from "../sidebar-state.mjs";
import "./nav-row.css";
import "./workspace-navigation.css";
import { UncertainLines, UncertainLinesContext } from "../thread-action";
import { useHoverPrefetch } from "../hooks/useHoverPrefetch";

export type PrefetchableSection = "System" | "Threads" | "Knowledge" | "Signals" | "Releases";

export function WorkspaceNavigation({
  systemActive,
  knowledgeActive = false,
  threadsActive,
  pins,
  onSystem,
  onThreads,
  onOpenPin,
  onUnpin,
  onSettings,
  onKnowledge,
  onSignals,
  signalsActive,
  onReleases,
  releasesActive,
  orgId,
  onOrganizationChange,
  projects,
  projectId,
  onProjectChange,
  onCreateProject,
  onPrefetchSection,
  connectPrompt,
}: {
  systemActive: boolean;
  knowledgeActive?: boolean;
  threadsActive: boolean;
  pins: {
    target: PinTarget;
    title: string;
    description: string;
    active: boolean;
  }[];
  onSettings: () => void;
  onKnowledge?: () => void;
  onSignals?: () => void;
  signalsActive?: boolean;
  onReleases?: () => void;
  releasesActive?: boolean;
  orgId: string;
  onOrganizationChange: (id: string) => void;
  projects: { id: string; name: string }[];
  projectId: string;
  onProjectChange: (id: string) => void;
  onCreateProject?: () => void;
  onSystem: () => void;
  onThreads: () => void;
  onOpenPin: (target: PinTarget) => void;
  onUnpin: (target: PinTarget) => void;
  onPrefetchSection?: (section: PrefetchableSection) => void;
  connectPrompt?: {
    onConnect: () => void;
    onBrowserOnly: () => void;
    busy?: boolean;
  };
}) {
  const mobileMenuId = useId();
  const prefetch = useHoverPrefetch();
  const prefetchHandlers = (section: PrefetchableSection) => onPrefetchSection ? {
    onPointerEnter: () => prefetch.schedule(section, () => onPrefetchSection(section)),
    onPointerLeave: () => prefetch.cancel(section),
    onFocus: () => prefetch.schedule(section, () => onPrefetchSection(section)),
    onBlur: () => prefetch.cancel(section),
  } : {};
  // An unpin's uncertain outcome (`App.tsx` `pin`) shows under the pins, even when none is left.
  const pinsUncertain = useContext(UncertainLinesContext)?.lines.some(line => line.scope.kind === "pins") ?? false;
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
  const [collapsed, setCollapsed] = useState(() => readSidebarCollapsed(() => window.localStorage));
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
    preferenceSaved(saveSidebarCollapsed(() => window.localStorage, value), "prefs:sidebar", "Menu preference could not be saved in this browser.");
  }
  const navigationContent = (compact = false) => (
    <div className={`nav-content${compact ? " nav-content-compact" : ""}`}>
      <nav aria-label="Chief" className="system-navigation">
        <Button className="nav-row"
          aria-label="Chief"
          title={compact ? "Chief" : undefined}
          variant={systemActive ? "secondary" : "ghost"}
          aria-current={systemActive ? "page" : undefined}
          {...prefetchHandlers("System")}
          onClick={() => {
            prefetch.cancel("System");
            navigate(onSystem);
          }}
        >
          <MessageCircle size={16} aria-hidden="true" />
          {!compact && "Chief"}
        </Button>
      </nav>
      <nav aria-label="Threads" className="nav-title-row" data-active={threadsActive || undefined}>
        <Button
          aria-label="Threads"
          title={compact ? "Threads" : undefined}
          className="nav-row nav-threads"
          variant={threadsActive ? "secondary" : "ghost"}
          aria-current={threadsActive ? "page" : undefined}
          {...prefetchHandlers("Threads")}
          onClick={() => { prefetch.cancel("Threads"); navigate(onThreads); }}
        >
          <MessagesSquare size={16} aria-hidden="true" />
          {!compact && "Threads"}
        </Button>
      </nav>
      {onKnowledge && <nav aria-label="Knowledge" className="nav-title-row" data-active={knowledgeActive || undefined}>
        <Button className="nav-row"
          aria-label="Knowledge"
          title={compact ? "Knowledge" : undefined}
          variant={knowledgeActive ? "secondary" : "ghost"}
          aria-current={knowledgeActive ? "page" : undefined}
          {...prefetchHandlers("Knowledge")}
          onClick={() => { prefetch.cancel("Knowledge"); navigate(onKnowledge); }}
        >
          <Library size={16} aria-hidden="true" />
          {!compact && "Knowledge"}
        </Button>
      </nav>}
      {onSignals && <nav aria-label="Signals"><Button aria-label="Signals" title={compact ? "Signals" : undefined} className="nav-row" variant="ghost" aria-current={signalsActive ? "page" : undefined} {...prefetchHandlers("Signals")} onClick={() => { prefetch.cancel("Signals"); navigate(onSignals); }}><Activity size={16} aria-hidden="true" />{!compact && "Signals"}</Button></nav>}
      {onReleases && <nav aria-label="Releases"><Button aria-label="Releases" title={compact ? "Releases" : undefined} className="nav-row" variant="ghost" aria-current={releasesActive ? "page" : undefined} {...prefetchHandlers("Releases")} onClick={() => { prefetch.cancel("Releases"); navigate(onReleases); }}><Package size={16} aria-hidden="true" />{!compact && "Releases"}</Button></nav>}
      {!compact && (pins.length > 0 || pinsUncertain) && <nav aria-label="Pinned">
        <div className="nav-section-label" aria-hidden="true">Pinned</div>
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
        <UncertainLines scope={{ kind: "pins" }} className="nav-uncertain" />
      </nav>}
    </div>
  );
  const accountMenu = <AccountMenu orgId={orgId}
    onOrganizationChange={id => navigate(() => onOrganizationChange(id))}
    onSettings={() => navigate(onSettings)} />;
  const connectAffordance = (compact = false) => {
    if (!connectPrompt) return null;
    if (compact) {
      return (
        <div className="flex justify-center">
          <Button
            type="button"
            variant="ghost"
            size="icon"
            aria-label="Connect your agent"
            title="Connect your agent"
            disabled={connectPrompt.busy}
            onClick={() => navigate(connectPrompt.onConnect)}
          >
            <Plug size={16} aria-hidden="true" />
          </Button>
        </div>
      );
    }
    return (
      <Item variant="outline" size="xs" className="relative flex-col items-start gap-1 bg-surface-panel/70 text-xs hover:bg-hover-solid has-focus-visible:border-stroke-strong has-focus-visible:bg-hover-solid has-disabled:pointer-events-none has-disabled:opacity-50">
        <button
          type="button"
          className="inline-flex max-w-full cursor-pointer items-center gap-1.5 text-left font-medium text-foreground outline-none after:absolute after:inset-0 after:rounded-lg"
          disabled={connectPrompt.busy}
          onClick={() => navigate(connectPrompt.onConnect)}
        >
          <Plug size={13} aria-hidden="true" className="shrink-0 text-muted-foreground" />
          <span className="truncate">Connect your agent</span>
        </button>
        <button
          type="button"
          className="relative cursor-pointer text-left text-muted-foreground outline-none hover:text-foreground hover:underline focus-visible:text-foreground focus-visible:underline"
          disabled={connectPrompt.busy}
          onClick={connectPrompt.onBrowserOnly}
        >
          Browser only
        </button>
      </Item>
    );
  };
  const projectPicker = (compact = false) => (
    <ProjectPicker
      projects={projects}
      value={projectId}
      onChange={onProjectChange}
      onCreateProject={onCreateProject ? () => navigate(onCreateProject) : undefined}
      compact={compact}
    />
  );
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
          className="mr-auto"
          variant="ghost"
          size="icon"
          aria-label="Open navigation"
          aria-haspopup="dialog"
          aria-controls={mobileOpen ? mobileMenuId : undefined}
          aria-expanded={mobileOpen}
          onClick={() => setMobileOpen(true)}
        >
          <HamsterLogo className="nav-logo-icon size-5" size={20} aria-hidden="true" />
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
              <Dialog.Title className="nav-brand" aria-label={`${PRODUCT_NAME} navigation`}>
                <HamsterLogo className="nav-logo-icon size-5" size={20} aria-hidden="true" />
              </Dialog.Title>
              <Dialog.Close
                render={<Button variant="ghost" size="icon" aria-label="Close navigation" />}
              >
                <X size={20} />
              </Dialog.Close>
            </div>
            {projectPicker()}
            {navigationContent()}
            <div className="mt-auto flex shrink-0 flex-col gap-2 pt-4">
              {connectAffordance(false)}
              {accountMenu}
            </div>
          </Dialog.Popup>
        </Dialog.Portal>
      </Dialog.Root>
      <div className="desktop-navigation">
        {!showContent ? (
          <div className="nav-brand-compact" role="img" aria-label="Hamster">
            <HamsterLogo className="nav-logo-icon size-5" size={20} aria-hidden="true" />
          </div>
        ) : (
          <div className="nav-brand" role="img" aria-label="Hamster">
            <HamsterLogo className="nav-logo-icon size-5" size={20} aria-hidden="true" />
          </div>
        )}
        {projectPicker(!showContent)}
        {navigationContent(!showContent)}
        <div className={`mt-auto flex shrink-0 flex-col gap-2 pt-4${!showContent ? " items-center" : ""}`}>
          {connectAffordance(!showContent)}
          {accountMenu}
        </div>
      </div>
      <ResizeHandle
        active={dragging}
        className="nav-resize-handle"
        role="separator"
        tabIndex={0}
        aria-label="Resize menu"
        aria-orientation="vertical"
        aria-valuemin={SIDEBAR_COLLAPSED_WIDTH}
        aria-valuemax={SIDEBAR_EXPANDED_WIDTH}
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
