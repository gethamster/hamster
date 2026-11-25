export const LIST_LAYOUT_KEY = 'studio.artifact-layout';
export const normalizeListLayout = (value, fallback = 'cloud') => ['grid', 'list', 'cloud', 'table'].includes(value) ? value : fallback;
export function readListLayout(storage, key = LIST_LAYOUT_KEY, fallback = 'cloud') {
  try { return normalizeListLayout(storage?.getItem(key), fallback); }
  catch { return fallback; }
}
export function saveListLayout(storage, value, key = LIST_LAYOUT_KEY) {
  if (!['grid', 'list', 'cloud', 'table'].includes(value)) return false;
  try { storage.setItem(key, value); return true; }
  catch { return false; }
}
export const THREAD_GROUP_KEY = 'studio.thread-group';
/** How the Threads list groups its rows: ungrouped (None) unless the person chose Status. */
export function readThreadGroup(storage, key = THREAD_GROUP_KEY) {
  try { return ['None', 'Status'].includes(storage?.getItem(key)) ? storage.getItem(key) : 'None'; }
  catch { return 'None'; }
}
export function saveThreadGroup(storage, value, key = THREAD_GROUP_KEY) {
  if (!['None', 'Status'].includes(value)) return false;
  try { storage.setItem(key, value); return true; }
  catch { return false; }
}
