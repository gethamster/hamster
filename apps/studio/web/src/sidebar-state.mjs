const KEY = "studio-sidebar";

export function readSidebarCollapsed(storage) {
  try {
    return storage.getItem(KEY) === "collapsed";
  } catch {
    return false;
  }
}

export function saveSidebarCollapsed(storage, collapsed) {
  try {
    storage.setItem(KEY, collapsed ? "collapsed" : "expanded");
    return true;
  } catch {
    return false;
  }
}

export const SIDEBAR_COLLAPSED_WIDTH = 64;
// Studio v1 sidebar width (13.6rem). The first-paint CSS default is .has-navigation's
// --sidebar-width in components/workspace-navigation.css; change both together.
export const SIDEBAR_EXPANDED_WIDTH = 218;

export function sidebarWidth(collapsed) {
  return collapsed ? SIDEBAR_COLLAPSED_WIDTH : SIDEBAR_EXPANDED_WIDTH;
}

export function sidebarDragWidth(startWidth, startX, currentX) {
  return Math.max(
    SIDEBAR_COLLAPSED_WIDTH,
    Math.min(SIDEBAR_EXPANDED_WIDTH, startWidth + currentX - startX),
  );
}

export function sidebarPointerOutcome(
  initialCollapsed,
  displacement,
  maxDistance,
) {
  if (maxDistance <= 5) return !initialCollapsed;
  if (initialCollapsed && displacement >= 20) return false;
  if (!initialCollapsed && displacement <= -20) return true;
  return initialCollapsed;
}
