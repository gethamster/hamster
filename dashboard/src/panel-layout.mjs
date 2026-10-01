const prefix = "foundry:panels:v1:";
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
export function movePanel(order, from, to) {
  const source = order.indexOf(from),
    target = order.indexOf(to);
  if (source < 0 || target < 0 || source === target) return [...order];
  const rest = order.filter((id) => id !== from);
  return [...rest.slice(0, target), from, ...rest.slice(target)];
}
export function loadPanelOrder(storage, scope, ids) {
  try {
    return reconcileOrder(JSON.parse(storage.getItem(prefix + scope)), ids);
  } catch {
    return [...ids];
  }
}
export function savePanelOrder(storage, scope, order) {
  if (!valid(order)) return false;
  try {
    storage.setItem(prefix + scope, JSON.stringify(order));
    return true;
  } catch {
    return false;
  }
}

const layoutPrefix = "foundry:panels:v2:";
const sides = ["left", "right", "top", "bottom"];
const validLayout = (value) =>
  value &&
  valid(value.order) &&
  ["horizontal", "vertical"].includes(value.orientation) &&
  Number.isFinite(value.ratio) &&
  value.ratio >= 0.25 &&
  value.ratio <= 0.75;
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
  };
}
export function resizeLayout(layout, ratio) {
  return {
    ...layout,
    ratio: Number.isFinite(ratio)
      ? Math.max(0.25, Math.min(0.75, ratio))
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
