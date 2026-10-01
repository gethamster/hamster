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
