import {
  Children,
  cloneElement,
  isValidElement,
  useEffect,
  useRef,
  useState,
  type ReactNode,
  type ReactElement,
} from "react";
import { GripVertical } from "lucide-react";
import {
  loadPanelOrder,
  movePanel,
  reconcileOrder,
  savePanelOrder,
} from "../panel-layout.mjs";
import "./reorderable-panels.css";

function readOrder(scope: string, ids: string[]): string[] {
  try {
    return loadPanelOrder(window.localStorage, scope, ids);
  } catch {
    return [...ids];
  }
}
function persistOrder(scope: string, order: string[]): boolean {
  try {
    return savePanelOrder(window.localStorage, scope, order);
  } catch {
    return false;
  }
}
type PanelProps = {
  id: string;
  label: string;
  children: ReactNode;
  hidden?: boolean;
};
/** A whole pane: its internal controls and content always travel together. */
export function Panel({ children }: PanelProps) {
  return <>{children}</>;
}

export function ReorderablePanels({
  scope,
  children,
  className = "",
}: {
  scope: string;
  children: ReactNode;
  className?: string;
}) {
  const panels = Children.toArray(children).filter(
    (child): child is ReactElement<PanelProps> =>
      isValidElement<PanelProps>(child) && child.type === Panel,
  );
  const ids = panels.map((panel) => panel.props.id);
  const [saved, setSaved] = useState<{ scope: string; order: string[] }>(
    () => ({ scope, order: readOrder(scope, ids) }),
  );
  const order: string[] =
    saved.scope === scope
      ? reconcileOrder(saved.order, ids)
      : readOrder(scope, ids);
  const visible = order.filter(
    (id) => !panels.find((panel) => panel.props.id === id)?.props.hidden,
  );
  const multiple = visible.length > 1;
  const container = useRef<HTMLDivElement>(null);
  const drag = useRef<{
    id: string;
    pointer: number;
    start: number;
    axis: "x" | "y";
    target: string;
  } | null>(null);
  const [dragging, setDragging] = useState<string | null>(null);
  const [target, setTarget] = useState<string | null>(null);
  const [announcement, setAnnouncement] = useState("");
  function cancel() {
    drag.current = null;
    setDragging(null);
    setTarget(null);
  }
  useEffect(cancel, [scope]);
  function move(id: string, destination: string) {
    const next = movePanel(order, id, destination);
    setSaved({ scope, order: next });
    const persisted = persistOrder(scope, next);
    const focused = document.activeElement;
    if (focused instanceof HTMLElement && container.current?.contains(focused))
      requestAnimationFrame(() => focused.focus({ preventScroll: true }));
    setAnnouncement(
      `${panels.find((p) => p.props.id === id)?.props.label} moved to position ${next.indexOf(id) + 1}.${persisted ? "" : " Layout could not be saved; this change lasts for this session."}`,
    );
  }
  return (
    <div
      ref={container}
      className={`reorderable-panels ${className}${multiple ? " is-split" : ""}`}
    >
      {order.map((id) => {
        const panel = panels.find((p) => p.props.id === id)!;
        return (
          <section
            key={id}
            data-panel-id={id}
            hidden={panel.props.hidden}
            aria-label={`${panel.props.label} pane`}
            className={`reorderable-panel${dragging === id ? " is-dragging" : ""}${target === id && dragging !== id ? (dragging && order.indexOf(dragging) < order.indexOf(id) ? " is-drop-target drop-after" : " is-drop-target") : ""}`}
          >
            {multiple && (
              <div className="pane-heading">
                <h2>{panel.props.label}</h2>
                <button
                  type="button"
                  className="panel-drag-handle"
                  aria-label={`Move ${panel.props.label} pane`}
                  title={`Drag to move ${panel.props.label}. Or use arrow keys.`}
                  onKeyDown={(event) => {
                    if (event.key === "Escape") {
                      cancel();
                      return;
                    }
                    if (
                      ![
                        "ArrowUp",
                        "ArrowDown",
                        "ArrowLeft",
                        "ArrowRight",
                        "Home",
                        "End",
                      ].includes(event.key)
                    )
                      return;
                    event.preventDefault();
                    const index = visible.indexOf(id);
                    const next =
                      event.key === "Home"
                        ? 0
                        : event.key === "End"
                          ? visible.length - 1
                          : index +
                            (["ArrowUp", "ArrowLeft"].includes(event.key)
                              ? -1
                              : 1);
                    if (visible[next]) move(id, visible[next]);
                  }}
                  onPointerDown={(event) => {
                    if (event.button !== 0) return;
                    event.preventDefault();
                    event.currentTarget.focus({ preventScroll: true });
                    event.currentTarget.setPointerCapture(event.pointerId);
                    const axis =
                      container.current &&
                      getComputedStyle(container.current).flexDirection ===
                        "row"
                        ? "x"
                        : "y";
                    drag.current = {
                      id,
                      pointer: event.pointerId,
                      start: axis === "x" ? event.clientX : event.clientY,
                      axis,
                      target: id,
                    };
                  }}
                  onPointerMove={(event) => {
                    const current = drag.current;
                    if (!current || current.pointer !== event.pointerId) return;
                    const position =
                      current.axis === "x" ? event.clientX : event.clientY;
                    if (Math.abs(position - current.start) < 5 && !dragging)
                      return;
                    setDragging(id);
                    const elements = Array.from(
                      container.current?.children || [],
                    ).filter(
                      (element): element is HTMLElement =>
                        element instanceof HTMLElement &&
                        !!element.dataset.panelId &&
                        !element.hidden,
                    );
                    const center = (element: HTMLElement) => {
                      const box = element.getBoundingClientRect();
                      return current.axis === "x"
                        ? box.left + box.width / 2
                        : box.top + box.height / 2;
                    };
                    const closest = elements.reduce<HTMLElement | null>(
                      (best, element) =>
                        !best ||
                        Math.abs(position - center(element)) <
                          Math.abs(position - center(best))
                          ? element
                          : best,
                      null,
                    );
                    current.target = closest?.dataset.panelId || id;
                    setTarget(current.target);
                    if (current.axis === "y") {
                      if (event.clientY < 64) window.scrollBy(0, -16);
                      else if (event.clientY > window.innerHeight - 64)
                        window.scrollBy(0, 16);
                    }
                  }}
                  onPointerUp={(event) => {
                    const current = drag.current;
                    if (!current || current.pointer !== event.pointerId) return;
                    if (current.target !== id) move(id, current.target);
                    cancel();
                    event.currentTarget.releasePointerCapture(event.pointerId);
                  }}
                  onPointerCancel={cancel}
                  onLostPointerCapture={cancel}
                >
                  <GripVertical size={16} aria-hidden="true" />
                </button>
              </div>
            )}
            {cloneElement(panel, { key: id })}
          </section>
        );
      })}
      <span className="sr-only" role="status" aria-live="polite">
        {announcement}
      </span>
    </div>
  );
}
