import { ResizeHandle } from "./ResizeHandle";
import { PageContent } from "./PageContent";
import {
  Children,
  Fragment,
  cloneElement,
  isValidElement,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type CSSProperties,
  type ReactNode,
  type ReactElement,
} from "react";
import {
  defaultLayout,
  finishResize,
  dockPanel,
  dockTarget,
  keyboardDock,
  layoutForSize,
  loadPanelLayout,
  rememberSize,
  reconcileOrder,
  resizeLayout,
  resizeBounds,
  resizeFromDelta,
  savePanelLayout,
} from "../panel-layout.mjs";
import "./reorderable-panels.css";

type Layout = {
  order: string[];
  orientation: "horizontal" | "vertical";
  ratio: number;
  /** The kept panel's pixel width (horizontal) and height (vertical). */
  sizes?: { horizontal?: number; vertical?: number };
};
type Side = "left" | "right" | "top" | "bottom";
type PanelProps = {
  id: string;
  label: string;
  children: ReactNode;
  hidden?: boolean;
  contentWidth?: "standard" | "wide" | "full" | "conversation";
  /** "page" blends the primary pane into the page and retains its header inset in every layout. */
  surface?: "panel" | "page" | "plain";
  /** A list page that scrolls inside itself: its content is a flex column with no overflow of its own. */
  fill?: boolean;
  /** Pixel constraints; defaults are 240px wide, 180px tall, and no maximum. */
  minWidth?: number;
  maxWidth?: number;
  minHeight?: number;
  maxHeight?: number;
};
export function Panel({ children }: PanelProps) {
  return <>{children}</>;
}
function readLayout(scope: string, ids: string[]): Layout {
  try {
    return loadPanelLayout(window.localStorage, scope, ids);
  } catch {
    return defaultLayout(ids) as Layout;
  }
}
function persist(scope: string, layout: Layout) {
  try {
    return savePanelLayout(window.localStorage, scope, layout);
  } catch {
    return false;
  }
}
/** Panes stack vertically at this width; reorderable-panels.css uses the same breakpoint. */
export const STACKED_PANES_QUERY = "(max-width: 700px)";
/** True while panes stack (≤700px); pages use it to show one pane at a time. */
export function useStackedPanes(): boolean {
  const [stacked, setStacked] = useState(() => window.matchMedia(STACKED_PANES_QUERY).matches);
  useEffect(() => {
    const media = window.matchMedia(STACKED_PANES_QUERY);
    const update = () => setStacked(media.matches);
    media.addEventListener("change", update);
    return () => media.removeEventListener("change", update);
  }, []);
  return stacked;
}

const arrowSide: Record<string, Side> = {
  ArrowLeft: "left",
  ArrowRight: "right",
  ArrowUp: "top",
  ArrowDown: "bottom",
};

export function ReorderablePanels({
  scope,
  children,
  className = "",
  hidden,
  keepSize,
}: {
  scope: string;
  children: ReactNode;
  className?: string;
  /** Keeps a mounted view (Chief) out of the layout while another page shows. */
  hidden?: boolean;
  /** A panel whose width or height is kept in pixels, not as a share of the space. */
  keepSize?: string;
}) {
  const panels = Children.toArray(children).filter(
    (child): child is ReactElement<PanelProps> =>
      isValidElement<PanelProps>(child) && child.type === Panel,
  );
  const ids = panels.map((panel) => panel.props.id);
  const [saved, setSaved] = useState<{ scope: string; layout: Layout }>(() => ({
    scope,
    layout: readLayout(scope, ids),
  }));
  const current = saved.scope === scope ? saved.layout : readLayout(scope, ids);
  const requested = {
    ...current,
    order: reconcileOrder(current.order, ids),
  } as Layout;
  const visible = requested.order.filter(
    (id) => !panels.find((p) => p.props.id === id)?.props.hidden,
  );
  const multiple = visible.length > 1;
  const narrow = useStackedPanes();
  const orientation = narrow ? "vertical" : requested.orientation;
  const container = useRef<HTMLDivElement>(null);
  const [size, setSize] = useState({ width: 0, height: 0 });
  const limits = (id: string) => {
    const props = panels.find((panel) => panel.props.id === id)?.props;
    return orientation === "horizontal"
      ? { min: props?.minWidth ?? 240, max: props?.maxWidth }
      : { min: props?.minHeight ?? 180, max: props?.maxHeight };
  };
  const bounds = resizeBounds(
    orientation === "horizontal" ? size.width : size.height,
    limits(visible[0]),
    limits(visible[1]),
  );
  // Preserve the saved preference while adapting the rendered split to available space.
  const layout: Layout = !multiple
    ? requested
    : keepSize
      ? layoutForSize(requested, keepSize, bounds.span, bounds, visible[0])
      : resizeLayout(requested, requested.ratio, bounds);
  /** A resized layout, with the kept panel's pixel size for this orientation. */
  const remember = (next: Layout): Layout =>
    keepSize ? rememberSize(next, keepSize, bounds.span, visible[0]) : next;
  useLayoutEffect(() => {
    const element = container.current;
    if (!element) return;
    const measure = () => {
      const box = element.getBoundingClientRect();
      setSize((previous) =>
        previous.width === box.width && previous.height === box.height
          ? previous
          : { width: box.width, height: box.height },
      );
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    return () => observer.disconnect();
  }, [scope]);
  const instructions = useId();
  const drag = useRef<{
    id: string;
    pointer: number;
    x: number;
    y: number;
    side: Side | null;
    started: boolean;
  } | null>(null);
  const keyboard = useRef<{ id: string; side: Side | null } | null>(null);
  const resize = useRef<{
    pointer: number;
    initial: Layout;
    current: Layout;
    initialRatio: number;
    startPointer: number;
    moved: boolean;
  } | null>(null);
  const [activeId, setActiveId] = useState<string | null>(null);
  const [target, setTarget] = useState<Side | null>(null);
  const [resizing, setResizing] = useState(false);
  const [announcement, setAnnouncement] = useState("");
  function cancel() {
    if (resize.current) setSaved({ scope, layout: finishResize(resize.current, true) });
    drag.current = null;
    keyboard.current = null;
    resize.current = null;
    setActiveId(null);
    setTarget(null);
    setResizing(false);
  }
  useEffect(() => {
    cancel();
  }, [scope, orientation]);
  useEffect(() => {
    const escape = (event: KeyboardEvent) => {
      if (
        event.key === "Escape" &&
        (drag.current || keyboard.current || resize.current)
      ) {
        event.preventDefault();
        cancel();
        setAnnouncement("Layout change cancelled.");
      }
    };
    window.addEventListener("keydown", escape);
    return () => window.removeEventListener("keydown", escape);
  }, [scope]);
  function commit(next: Layout, message: string) {
    setSaved({ scope, layout: next });
    const success = persist(scope, next);
    setAnnouncement(
      `${message}${success ? "" : " Layout could not be saved; changes remain in this session."}`,
    );
  }
  function finishPointerResize(pointer: number) {
    const state = resize.current;
    if (!state || state.pointer !== pointer) return;
    // Clear first: releasing capture can dispatch another terminal event.
    resize.current = null;
    setResizing(false);
    if (state.moved) commit(finishResize(state), "Pane sizes saved.");
  }
  function dock(id: string, side: Side) {
    const focused = document.activeElement;
    commit(
      dockPanel(layout, id, side) as Layout,
      `${panels.find((p) => p.props.id === id)?.props.label} docked ${side}.`,
    );
    if (focused instanceof HTMLElement && container.current?.contains(focused))
      requestAnimationFrame(() => focused.focus({ preventScroll: true }));
  }
  const separator = (
    <ResizeHandle
      active={resizing}
      role="separator"
      tabIndex={0}
      className="pane-resizer"
      aria-label="Resize panes"
      aria-orientation={
        orientation === "horizontal" ? "vertical" : "horizontal"
      }
      aria-valuemin={Math.round(bounds.min * 100)}
      aria-valuemax={Math.round(bounds.max * 100)}
      aria-valuenow={Math.round(layout.ratio * 100)}
      aria-valuetext={`First pane ${Math.round(layout.ratio * 100)} percent`}
      onKeyDown={(event) => {
        const step: Record<string, number | undefined> =
          orientation === "horizontal"
            ? { ArrowLeft: -0.05, ArrowRight: 0.05 }
            : { ArrowUp: -0.05, ArrowDown: 0.05 };
        const delta = step[event.key];
        if (delta === undefined && event.key !== "Home" && event.key !== "End")
          return;
        event.preventDefault();
        const ratio =
          event.key === "Home"
            ? bounds.min
            : event.key === "End"
              ? bounds.max
              : layout.ratio + (delta ?? 0);
        commit(remember(resizeLayout(layout, ratio, bounds)), "Pane sizes saved.");
      }}
      onPointerDown={(event) => {
        if (event.button !== 0) return;
        cancel();
        event.preventDefault();
        event.currentTarget.focus({ preventScroll: true });
        event.currentTarget.setPointerCapture(event.pointerId);
        const first = container.current
          ?.querySelector<HTMLElement>(":scope > [data-position='0']")
          ?.getBoundingClientRect();
        const actualRatio =
          first && bounds.span > 0
            ? (orientation === "horizontal" ? first.width : first.height) /
              bounds.span
            : layout.ratio;
        resize.current = {
          pointer: event.pointerId,
          initial: requested,
          current: layout,
          initialRatio: actualRatio,
          moved: false,
          startPointer:
            orientation === "horizontal" ? event.clientX : event.clientY,
        };
        setResizing(true);
      }}
      onPointerMove={(event) => {
        const state = resize.current;
        if (!state || state.pointer !== event.pointerId) return;
        const pointer =
          orientation === "horizontal" ? event.clientX : event.clientY;
        state.moved ||= pointer !== state.startPointer;
        if (!state.moved) return;
        state.current = remember(
          resizeFromDelta(
            state.initial,
            state.initialRatio,
            pointer - state.startPointer,
            bounds,
          ),
        );
        setSaved({ scope, layout: state.current });
      }}
      onPointerUp={(event) => {
        finishPointerResize(event.pointerId);
        if (event.currentTarget.hasPointerCapture(event.pointerId))
          event.currentTarget.releasePointerCapture(event.pointerId);
      }}
      onPointerCancel={(event) => finishPointerResize(event.pointerId)}
      onLostPointerCapture={(event) => finishPointerResize(event.pointerId)}
    />
  );
  return (
    <div
      ref={container}
      hidden={hidden}
      className={`reorderable-panels ${className}${multiple ? " is-split" : ""}${resizing ? " is-resizing" : ""}${activeId ? " is-docking" : ""}`}
      data-orientation={orientation}
      style={
        {
          "--pane-ratio": layout.ratio,
          "--pane-rest": 1 - layout.ratio,
        } as CSSProperties
      }
    >
      {layout.order.map((id) => {
        const panel = panels.find((p) => p.props.id === id)!;
        return (
          <Fragment key={id}>
            <section
              data-panel-id={id}
              data-surface={panel.props.surface ?? "panel"}
              data-fill={panel.props.fill || undefined}
              data-position={visible.indexOf(id)}
              hidden={panel.props.hidden}
              aria-label={`${panel.props.label} pane`}
              className={`reorderable-panel${activeId === id ? " is-dragging" : ""}`}
            >
              {multiple && (
                <button
                  type="button"
                  className="panel-drag-handle"
                  aria-label={`Move ${panel.props.label} pane`}
                  aria-describedby={instructions}
                  aria-pressed={activeId === id}
                  onKeyDown={(event) => {
                    if (arrowSide[event.key] && !keyboard.current) {
                      event.preventDefault();
                      const side = arrowSide[event.key];
                      const sameAxis =
                        orientation === "horizontal"
                          ? side === "left" || side === "right"
                          : side === "top" || side === "bottom";
                      if (sameAxis) dock(id, side);
                      else {
                        keyboard.current = { id, side };
                        setActiveId(id);
                        setTarget(side);
                        setAnnouncement(`Press Enter to dock ${panel.props.label} ${side}.`);
                      }
                      return;
                    }
                    const next = keyboardDock(
                      keyboard.current
                        ? { active: true, side: keyboard.current.side }
                        : null,
                      event.key,
                    );
                    if (!next) return;
                    event.preventDefault();
                    if (next.commit && next.side)
                      dock(keyboard.current?.id || id, next.side as Side);
                    keyboard.current = next.active
                      ? { id, side: next.side as Side | null }
                      : null;
                    setActiveId(next.active ? id : null);
                    setTarget(next.side as Side | null);
                    if (next.active && next.side)
                      setAnnouncement(`Press Enter to dock ${panel.props.label} ${next.side}.`);
                    if (!next.active) {
                      setTarget(null);
                      if (!next.commit)
                        setAnnouncement("Layout change cancelled.");
                    }
                  }}
                  onBlur={() => {
                    if (keyboard.current?.id === id) {
                      cancel();
                      setAnnouncement("Layout preview cancelled.");
                    }
                  }}
                  onPointerDown={(event) => {
                    if (event.button !== 0) return;
                    cancel();
                    event.preventDefault();
                    event.currentTarget.focus({ preventScroll: true });
                    event.currentTarget.setPointerCapture(event.pointerId);
                    drag.current = {
                      id,
                      pointer: event.pointerId,
                      x: event.clientX,
                      y: event.clientY,
                      side: null,
                      started: false,
                    };
                  }}
                  onPointerMove={(event) => {
                    const state = drag.current,
                      box = container.current?.getBoundingClientRect();
                    if (!state || state.pointer !== event.pointerId || !box)
                      return;
                    if (
                      !state.started &&
                      Math.hypot(
                        event.clientX - state.x,
                        event.clientY - state.y,
                      ) < 5
                    )
                      return;
                    state.started = true;
                    const side = dockTarget(
                      box,
                      event.clientX,
                      event.clientY,
                    ) as Side | null;
                    if (side && side !== state.side)
                      setAnnouncement(`Release to dock ${panel.props.label} ${side}.`);
                    state.side = side;
                    setActiveId(id);
                    setTarget(side);
                  }}
                  onPointerUp={(event) => {
                    const state = drag.current;
                    if (!state || state.pointer !== event.pointerId) return;
                    if (state.started && state.side) dock(id, state.side);
                    cancel();
                    event.currentTarget.releasePointerCapture(event.pointerId);
                  }}
                  onPointerCancel={cancel}
                  onLostPointerCapture={() => {
                    if (drag.current) cancel();
                  }}
                >
                  <span aria-hidden="true" />
                </button>
              )}
              <PageContent className="pane-content" width={panel.props.contentWidth ?? "full"}>
                {cloneElement(panel, { key: id })}
              </PageContent>
            </section>
            {multiple && visible[0] === id && separator}
          </Fragment>
        );
      })}
      {/* Where the pane will land: a neutral zone, no label over the content. */}
      {activeId && target && (
        <div className="pane-drop-preview" data-side={target} aria-hidden="true" />
      )}
      <span id={instructions} className="sr-only">
        Drag to a workspace edge to dock. Arrow keys move along the current
        layout. Perpendicular arrows preview a new layout. Enter confirms,
        Escape cancels. Space starts a docking preview.
      </span>
      <span className="sr-only" role="status" aria-live="polite">
        {announcement}
      </span>
    </div>
  );
}
