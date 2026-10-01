const KEY = "foundry-sidebar";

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

export function shouldCollapseSidebar(startX, endX) {
  return startX - endX >= 40;
}
