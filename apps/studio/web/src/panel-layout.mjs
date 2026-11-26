const prefix = "studio:panels:v1:";
const valid = (value) =>
  Array.isArray(value) &&
  value.length <= 100 &&
  value.every(
    (id) => typeof id === "string" && id.length > 0 && id.length < 200,
  );
export function reconcileOrder(saved, ids) {
  const known = valid(saved) ? saved.filter((id) => ids.includes(id)) : [];
  return [...new Set([...known, ...ids])];
}
export function loadPanelOrder(storage, scope, ids) {
  try {
    return reconcileOrder(JSON.parse(storage.getItem(prefix + scope)), ids);
  } catch {
    return [...ids];
  }
}
const layoutPrefix = "studio:panels:v2:";
const sides = ["left", "right", "top", "bottom"];
const validSize = (value) => value === undefined || (Number.isFinite(value) && value > 0 && value < 100000);
const validSizes = (value) =>
  value === undefined ||
  (value !== null &&
    typeof value === "object" &&
    validSize(value.horizontal) &&
    validSize(value.vertical));
const validLayout = (value) =>
  value &&
  valid(value.order) &&
  validSizes(value.sizes) &&
  ["horizontal", "vertical"].includes(value.orientation) &&
  Number.isFinite(value.ratio) &&
  value.ratio >= 0 &&
  value.ratio <= 1;
export function defaultLayout(ids) {
  return { order: [...ids], orientation: "horizontal", ratio: 2 / 3 };
}
export function dockPanel(layout, id, side) {
  if (!layout.order.includes(id) || !sides.includes(side))
    return { ...layout, order: [...layout.order] };
  const first = side === "left" || side === "top";
  const rest = layout.order.filter((item) => item !== id);
  const order = first ? [id, ...rest] : [...rest, id];
  return {
    order,
    orientation:
      side === "left" || side === "right" ? "horizontal" : "vertical",
    ratio: order[0] === layout.order[0] ? layout.ratio : 1 - layout.ratio,
    ...(layout.sizes ? { sizes: { ...layout.sizes } } : {}),
  };
}
export function resizeLayout(layout, ratio, bounds = { min: 0, max: 1 }) {
  return {
    ...layout,
    ratio: Number.isFinite(ratio)
      ? Math.max(bounds.min, Math.min(bounds.max, ratio))
      : layout.ratio,
  };
}
export function dockTarget(rect, x, y) {
  if (!rect.width || !rect.height) return null;
  const horizontal = (x - rect.left) / rect.width,
    vertical = (y - rect.top) / rect.height;
  if (horizontal < 0 || horizontal > 1 || vertical < 0 || vertical > 1)
    return null;
  const distances = [horizontal, 1 - horizontal, vertical, 1 - vertical];
  const distance = Math.min(...distances);
  return distance > 0.3 ? null : sides[distances.indexOf(distance)];
}
export function keyboardDock(state, key) {
  if (key === "Escape") return { active: false, side: null, commit: false };
  if (!state?.active)
    return key === " " || key === "Enter"
      ? { active: true, side: null, commit: false }
      : null;
  const side = {
    ArrowLeft: "left",
    ArrowRight: "right",
    ArrowUp: "top",
    ArrowDown: "bottom",
  }[key];
  if (side) return { active: true, side, commit: false };
  if (key === "Enter" || key === " ")
    return { active: false, side: state.side, commit: !!state.side };
  return null;
}
export function loadPanelLayout(storage, scope, ids) {
  try {
    const raw = storage.getItem(layoutPrefix + scope);
    if (raw === null) {
      const initial = defaultLayout(ids);
      const order = loadPanelOrder(storage, scope, ids);
      return {
        ...initial,
        order,
        ratio: order[0] === ids[0] ? initial.ratio : 1 - initial.ratio,
      };
    }
    const layout = JSON.parse(raw);
    return validLayout(layout)
      ? { ...layout, order: reconcileOrder(layout.order, ids) }
      : defaultLayout(ids);
  } catch {
    return defaultLayout(ids);
  }
}
export function savePanelLayout(storage, scope, layout) {
  if (!validLayout(layout)) return false;
  try {
    storage.setItem(layoutPrefix + scope, JSON.stringify(layout));
    return true;
  } catch {
    return false;
  }
}

/** Limits are pixels; unavailable space is shared proportionally, never overflowed. */
export function resizeBounds(total, first = {}, second = {}, gap = 10) {
  const span = Math.max(0, (Number.isFinite(total) ? total : 0) - gap);
  if (span === 0) return { min: 0.5, max: 0.5, span };
  const limits = (value) => {
    const min = Number.isFinite(value.min) && value.min >= 0 ? value.min : 0;
    const max =
      Number.isFinite(value.max) && value.max >= 0
        ? Math.max(min, value.max)
        : Infinity;
    return { min, max };
  };
  const a = limits(first),
    b = limits(second);
  if (a.min + b.min > span) {
    const ratio = a.min / (a.min + b.min);
    return { min: ratio, max: ratio, span };
  }
  if (a.max + b.max < span) {
    const ratio = a.max + b.max > 0 ? a.max / (a.max + b.max) : 0.5;
    return { min: ratio, max: ratio, span };
  }
  return {
    min: Math.max(a.min, span - b.max) / span,
    max: Math.min(a.max, span - b.min) / span,
    span,
  };
}
export function resizeFromDelta(layout, initialRatio, delta, bounds) {
  const ratio =
    bounds.span > 0 && Number.isFinite(delta)
      ? initialRatio + delta / bounds.span
      : initialRatio;
  return resizeLayout(layout, ratio, bounds);
}

/** Only an explicit cancellation rolls a resize back. */
export function finishResize(session, cancelled = false) {
  return cancelled || !session.moved ? session.initial : session.current;
}

/**
 * A kept panel's pixel size, per orientation: its width when docked left or right, its height at
 * the top or bottom. The split shown is that size inside the space there is now, clamped to the
 * bounds, so a size saved on a big screen still fits a small one. Without a saved size it is the
 * saved ratio. `first` is the panel shown first.
 */
export function layoutForSize(layout, id, span, bounds, first = layout.order[0]) {
  const size = layout.sizes?.[layout.orientation];
  if (!id || !Number.isFinite(size) || !(span > 0) || !layout.order.includes(id))
    return resizeLayout(layout, layout.ratio, bounds);
  const share = size / span;
  return resizeLayout(layout, first === id ? share : 1 - share, bounds);
}

/** Records the kept panel's current pixel size for the layout's orientation. */
export function rememberSize(layout, id, span, first = layout.order[0]) {
  if (!id || !(span > 0) || !layout.order.includes(id)) return layout;
  const share = first === id ? layout.ratio : 1 - layout.ratio;
  const size = Math.round(share * span);
  if (!(size > 0)) return layout;
  return { ...layout, sizes: { ...layout.sizes, [layout.orientation]: size } };
}
